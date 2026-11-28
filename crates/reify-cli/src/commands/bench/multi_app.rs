//! Four local task fixtures exercised through production MCP discovery and CDP.
use super::{
    Browser, CliBuilder, CliError, CompileMetrics, Configuration, OwnedServer, Rpc,
    benchmark_probe, bounded, cleanup_browsers, digest, ensure_output_absent, failure, finish,
};
use crate::args::{BenchArgs, BenchFormat};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderValue, Request, header},
    middleware,
    response::{Html, IntoResponse},
    routing::{get, post},
};
use reify_probe::{ProbeEngine, process};
use reify_server::ReifyServer;
use reify_synth::SynthEngine;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    path::{Path as FsPath, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tiktoken_rs::CoreBPE;
use url::Url;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum App {
    ShopV1,
    TrackerV1,
    BookingV1,
    DocsV1,
}
impl App {
    const ALL: [Self; 4] = [Self::ShopV1, Self::TrackerV1, Self::BookingV1, Self::DocsV1];
    fn id(self) -> &'static str {
        match self {
            Self::ShopV1 => "shop-v1",
            Self::TrackerV1 => "tracker-v1",
            Self::BookingV1 => "booking-v1",
            Self::DocsV1 => "docs-v1",
        }
    }
    fn goal(self) -> &'static str {
        match self {
            Self::ShopV1 => "search products by category and price, inspect reviews, add to cart",
            Self::TrackerV1 => "search issues and update issue status",
            Self::BookingV1 => "search flights, select a flight, book passenger itinerary",
            Self::DocsV1 => "research documents, navigation links and contact points",
        }
    }
    fn task_steps(self) -> usize {
        match self {
            Self::ShopV1 | Self::BookingV1 | Self::DocsV1 => 3,
            Self::TrackerV1 => 2,
        }
    }
    fn expected_endpoints(self) -> &'static [&'static str] {
        match self {
            Self::ShopV1 => &[
                "/api/products/search",
                "/api/products/12345/reviews",
                "/api/cart",
            ],
            Self::TrackerV1 => &["/graphql", "/graphql", "/graphql"],
            Self::BookingV1 => &[
                "/api/flights/search",
                "/api/flights/731/select",
                "/api/bookings",
            ],
            Self::DocsV1 => &["/"],
        }
    }
    fn warm_endpoints(self) -> &'static [&'static str] {
        match self {
            Self::ShopV1 => &[
                "/api/products/search",
                "/api/products/12345/reviews",
                "/api/cart",
            ],
            Self::TrackerV1 => &["/graphql", "/graphql"],
            Self::BookingV1 => &[
                "/api/flights/search",
                "/api/flights/731/select",
                "/api/bookings",
            ],
            Self::DocsV1 => &["/"],
        }
    }
}

#[derive(Clone, Default)]
struct AppState {
    counts: Arc<Mutex<BTreeMap<String, u64>>>,
}
impl AppState {
    fn record(&self, path: &str) {
        if let Ok(mut counts) = self.counts.lock() {
            *counts.entry(path.to_owned()).or_default() += 1;
        }
    }
    fn snapshot(&self) -> BTreeMap<String, u64> {
        self.counts
            .lock()
            .map(|map| map.clone())
            .unwrap_or_default()
    }
    fn verify_steps(
        &self,
        before: &BTreeMap<String, u64>,
        expected: &[&str],
    ) -> Result<(), CliError> {
        let after = self.snapshot();
        let mut delta = BTreeMap::<String, u64>::new();
        for path in expected {
            *delta.entry((*path).to_owned()).or_default() += 1;
        }
        for (path, count) in &delta {
            let current = after.get(path).copied().unwrap_or_default();
            let previous = before.get(path).copied().unwrap_or_default();
            if current.saturating_sub(previous) != *count {
                return Err(failure(format!(
                    "multi-app fixture expected {count} successful {path} calls, observed {}",
                    current.saturating_sub(previous)
                )));
            }
        }
        let changed: BTreeMap<_, _> = after
            .iter()
            .filter_map(|(path, count)| {
                let delta = count.saturating_sub(before.get(path).copied().unwrap_or_default());
                (delta > 0).then_some((path.clone(), delta))
            })
            .collect();
        if changed != delta {
            return Err(failure(format!(
                "multi-app fixture observed unexpected task calls: {changed:?}"
            )));
        }
        Ok(())
    }
}

struct Fixture {
    server: OwnedServer,
    state: AppState,
}
impl Fixture {
    async fn start(app: App) -> Result<Self, CliError> {
        let state = AppState::default();
        let router = app_router(app, state.clone());
        let server = OwnedServer::start(router).await?;
        Ok(Self { server, state })
    }
    fn url(&self) -> &Url {
        &self.server.url
    }
}

fn app_router(app: App, state: AppState) -> Router {
    let root_state = state.clone();
    let router = Router::new().route(
        "/",
        get(move || {
            let state = root_state.clone();
            async move {
                state.record("/");
                Html(page(app))
            }
        }),
    );
    let router = match app {
        App::ShopV1 => router
            .route("/api/products/search", get(shop_search))
            .route("/api/products/{product_id}/reviews", get(shop_reviews))
            .route("/api/cart", post(shop_cart))
            .with_state(state),
        App::TrackerV1 => router.route("/graphql", post(tracker_graphql)).with_state(state),
        App::BookingV1 => router
            .route("/api/flights/search", get(booking_search))
            .route("/api/flights/{flight_id}/select", post(booking_select))
            .route("/api/bookings", post(booking_create))
            .with_state(state),
        App::DocsV1 => router
            .route("/about", get(|| async { Html("<main><h1>About the Research Hub</h1><p>Independent research methods and evidence standards.</p></main>") }))
            .with_state(state),
    };
    router.layer(middleware::from_fn(
        |request: Request<axum::body::Body>, next: middleware::Next| async move {
            let mut response = next.run(request).await.into_response();
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        },
    ))
}

async fn shop_search(
    State(state): State<AppState>,
    Query(query): Query<BTreeMap<String, String>>,
) -> Json<Value> {
    state.record("/api/products/search");
    Json(
        json!({"items":[{"id":"12345","name":"Field Notebook","category":"science","price":18.5}],"total":1,"filters":{"q":query.get("q"),"category":query.get("category"),"max_price":query.get("max_price")}}),
    )
}
async fn shop_reviews(
    State(state): State<AppState>,
    Path(product_id): Path<String>,
) -> Json<Value> {
    state.record("/api/products/12345/reviews");
    let reviews: Vec<_> = (0..96)
        .map(|index| {
            json!({"id":format!("review-{index:03}"),"rating":5,"body":"A carefully documented field notebook with durable paper and archival binding. ".repeat(28),"metadata":{"verified":true,"tags":["field","research","archival","science","field","research","archival","science","field","research","archival","science","field","research","archival","science","field","research","archival","science","field","research","archival","science"]}})
        })
        .collect();
    Json(json!({"productId":product_id,"reviews":reviews,"total":96}))
}
async fn shop_cart(State(state): State<AppState>, Json(body): Json<Value>) -> Json<Value> {
    state.record("/api/cart");
    let items = body.get("items").cloned().unwrap_or_else(|| json!([]));
    Json(json!({"order":{"id":"order-bench-1","status":"accepted","items":items}}))
}
async fn booking_search(
    State(state): State<AppState>,
    Query(query): Query<BTreeMap<String, String>>,
) -> Json<Value> {
    state.record("/api/flights/search");
    Json(
        json!({"flights":[{"id":"731","origin":query.get("origin"),"destination":query.get("destination"),"date":query.get("date"),"flightNumber":"RF731","depart":"09:10","arrive":"11:45","price":245.5}]}),
    )
}
async fn booking_select(
    State(state): State<AppState>,
    Path(flight_id): Path<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    state.record("/api/flights/731/select");
    Json(
        json!({"flightId":flight_id,"seat":body.get("seat").cloned().unwrap_or(json!("12A")),"status":"selected"}),
    )
}
async fn booking_create(State(state): State<AppState>, Json(body): Json<Value>) -> Json<Value> {
    state.record("/api/bookings");
    Json(
        json!({"booking":{"reference":"RF-BOOK-731","flightId":body.pointer("/flight/id"),"passenger":body.get("passenger"),"status":"confirmed"}}),
    )
}
async fn tracker_graphql(State(state): State<AppState>, Json(body): Json<Value>) -> Json<Value> {
    state.record("/graphql");
    let query = body["query"].as_str().unwrap_or_default();
    if query.contains("__schema") {
        return Json(tracker_schema());
    }
    let operation = body["operationName"].as_str().unwrap_or_default();
    if operation.contains("updateIssueStatus") || query.contains("updateIssueStatus") {
        Json(
            json!({"data":{"updateIssueStatus":{"id":"ISSUE-7","title":"Printer cannot scan","status":"In Progress"}}}),
        )
    } else {
        Json(
            json!({"data":{"searchIssues":[{"id":"ISSUE-7","title":"Printer cannot scan","status":"Open"}]}}),
        )
    }
}

fn named(kind: &str, name: &str) -> Value {
    json!({"kind":kind,"name":name,"ofType":null})
}
fn non_null(inner: Value) -> Value {
    json!({"kind":"NON_NULL","name":null,"ofType":inner})
}
fn field(name: &str, ty: Value, args: Vec<Value>) -> Value {
    json!({"name":name,"type":ty,"args":args})
}
fn argument(name: &str, ty: Value) -> Value {
    json!({"name":name,"type":ty,"defaultValue":null})
}
fn tracker_schema() -> Value {
    let issue = named("OBJECT", "Issue");
    json!({"data":{"__schema":{
        "queryType":{"name":"Query"},"mutationType":{"name":"Mutation"},"subscriptionType":null,
        "types":[
            {"kind":"OBJECT","name":"Query","fields":[field("searchIssues",non_null(json!({"kind":"LIST","name":null,"ofType":non_null(issue.clone())})),vec![argument("term",non_null(named("SCALAR","String")))])]},
            {"kind":"OBJECT","name":"Mutation","fields":[field("updateIssueStatus",non_null(issue.clone()),vec![argument("id",non_null(named("SCALAR","ID"))),argument("status",non_null(named("SCALAR","String")))])]},
            {"kind":"OBJECT","name":"Issue","fields":[field("id",non_null(named("SCALAR","ID")),vec![]),field("title",named("SCALAR","String"),vec![]),field("status",named("SCALAR","String"),vec![])]},
            {"kind":"SCALAR","name":"String"},{"kind":"SCALAR","name":"ID"},{"kind":"SCALAR","name":"Boolean"}
        ]
    }}})
}

fn page(app: App) -> &'static str {
    match app {
        App::ShopV1 => SHOP_HTML,
        App::TrackerV1 => TRACKER_HTML,
        App::BookingV1 => BOOKING_HTML,
        App::DocsV1 => DOCS_HTML,
    }
}

const SHOP_HTML: &str = r#"<!doctype html><html><head><title>Field Supply</title></head><body><main><h1>Field Supply</h1><form id="search"><input name="q" required value="notebook"><select name="category"><option value="science">Science</option></select><input name="max_price" value="50"><button>Search products</button></form><button id="add">Add to cart</button><pre id="result"></pre></main><script>
async function get(url){const r=await fetch(url);if(!r.ok)throw Error('API');return r.json()}
const form=document.querySelector('#search');form.addEventListener('submit',e=>{e.preventDefault();const p=new URLSearchParams(new FormData(form));window.searchPending=get('/api/products/search?'+p)});
async function runTask(capture=false){form.elements.q.value='notebook';form.elements.category.value='science';form.elements.max_price.value='50';if(capture){await get('/api/products/search?q=notebook&category=science&max_price=50&tracking=0');await get('/api/products/search?q=notebook&category=science&max_price=50&tracking=1')}form.requestSubmit();const search=await window.searchPending;const reviews=await get('/api/products/12345/reviews');const order=await (await fetch('/api/cart',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({items:[{sku:'12345',quantity:1}]})})).json();const value={search,reviews,order};document.querySelector('#result').textContent=JSON.stringify(value);return value}
window.runTask=runTask;window.appReady=runTask(true);
</script></body></html>"#;

const TRACKER_HTML: &str = r#"<!doctype html><html><head><title>Issue Desk</title></head><body><main><h1>Issue Desk</h1><form id="issue"><input name="term" value="printer"><select name="status"><option>In Progress</option></select><button>Update issue</button></form><pre id="result"></pre></main><script>
const schemaQuery='query IntrospectionQuery { __schema { queryType { name } mutationType { name } subscriptionType { name } types { kind name fields { name args { name type { kind name ofType { kind name ofType { kind name ofType { kind name } } } } defaultValue } type { kind name ofType { kind name ofType { kind name } } } } inputFields { name type { kind name ofType { kind name } } defaultValue } enumValues { name } } } }';
async function gql(query,operationName,variables={}){const r=await fetch('/graphql',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({query,operationName,variables})});if(!r.ok)throw Error('GraphQL');return r.json()}
async function runTask(capture=false){let schema=null;if(capture)schema=await gql(schemaQuery,'IntrospectionQuery');const issue=await gql('query SearchIssues($term:String!){searchIssues(term:$term){id title status}}','SearchIssues',{term:'printer'});const mutation=await gql('mutation UpdateIssueStatus($id:ID!,$status:String!){updateIssueStatus(id:$id,status:$status){id title status}}','UpdateIssueStatus',{id:'ISSUE-7',status:'In Progress'});const value={issue,mutation};document.querySelector('#result').textContent=JSON.stringify(value);return value}
window.runTask=runTask;window.appReady=runTask(true);
</script></body></html>"#;

const BOOKING_HTML: &str = r#"<!doctype html><html><head><title>Route Finder</title></head><body><main><h1>Route Finder</h1><form id="search"><input name="origin" value="SFO"><input name="destination" value="SEA"><input name="date" value="2026-12-15"><button>Find flights</button></form><section id="choice" hidden><button id="select">Select RF731</button></section><form id="passenger" hidden><input name="first_name" value="Ada"><input name="last_name" value="Lovelace"><button>Confirm passenger</button></form><pre id="result"></pre></main><script>
async function jsonFetch(url,options){const r=await fetch(url,options);if(!r.ok)throw Error('API');return r.json()}
const searchForm=document.querySelector('#search'),passengerForm=document.querySelector('#passenger');searchForm.addEventListener('submit',e=>{e.preventDefault();const p=new URLSearchParams(new FormData(searchForm));window.searchPending=jsonFetch('/api/flights/search?'+p)});document.querySelector('#select').addEventListener('click',()=>{window.selectPending=jsonFetch('/api/flights/731/select',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({seat:'12A'})})});passengerForm.addEventListener('submit',e=>{e.preventDefault();window.bookingPending=jsonFetch('/api/bookings',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({flight:{id:'731'},passenger:{first_name:passengerForm.elements.first_name.value,last_name:passengerForm.elements.last_name.value}})})});
async function runTask(){searchForm.elements.origin.value='SFO';searchForm.elements.destination.value='SEA';searchForm.elements.date.value='2026-12-15';searchForm.requestSubmit();const search=await window.searchPending;document.querySelector('#choice').hidden=false;document.querySelector('#select').click();const selection=await window.selectPending;passengerForm.hidden=false;passengerForm.requestSubmit();const booking=await window.bookingPending;const value={search,selection,booking};document.querySelector('#result').textContent=JSON.stringify(value);return value}
window.runTask=runTask;window.appReady=runTask();
</script></body></html>"#;

// The contact href is a Cloudflare XOR-obfuscated address; plaintext is absent from the HTML.
const DOCS_HTML: &str = r##"<!doctype html><html><head><title>Open Research Hub</title></head><body><nav><a href="/about">About</a><a href="#methods">Methods</a></nav><main><h1>Open Research Hub</h1><p>Independent research notes, verified references, and methods for evaluating public evidence.</p><h2 id="methods">Methods</h2><p>Each report records its source, publication date, sampling limits, and the steps used to reproduce its result. Reviewers distinguish measured observations from interpretation and preserve enough context for another researcher to repeat the work.</p><p>Long-form research is organized into searchable sections with clear definitions, source links, and a concise account of uncertainty. The repository retains prior revisions so readers can trace changes across time.</p><h2 id="standards">Evidence Standards</h2><p>Claims are checked against primary sources where possible. A second reviewer records disagreements, corrects factual errors, and links every change to the supporting material. Data is summarized with its collection window and known limitations.</p><p>Public methods are designed to make each analysis reproducible without requiring private accounts or external services. Archived source material is reviewed for integrity before it is cited.</p><h2 id="contact">Contact</h2><p>Questions about evidence and research practice are welcome. <a href="/cdn-cgi/l/email-protection#2d5f485e484c5f4e456d425d48435f485e484c5f4e4545584f03425f4a" rel="nofollow">Contact the research team</a></p><p>Updates include methods notes, replication reports, and new source collections. Readers can follow navigation links to the <a href="/about">project overview</a>.</p></main><footer><p>Cookie policy and site footer</p></footer><script>
function cfEmail(hex){const key=parseInt(hex.slice(0,2),16);let out='';for(let i=2;i<hex.length;i+=2)out+=String.fromCharCode(parseInt(hex.slice(i,i+2),16)^key);return out}
function runTask(){const main=document.querySelector('main');const documentText=Array.from(main.children).map(el=>{const tag=el.tagName.toLowerCase();const text=el.textContent.trim().replace(/\s+/g,' ');if(/^h[1-6]$/.test(tag))return '#'.repeat(Number(tag[1]))+' '+text;if(tag==='p')return text;return ''}).filter(Boolean).join('\n\n');const seen=new Set();const links=Array.from(document.querySelectorAll('a[href]')).map(a=>{let href=new URL(a.href);if(href.pathname==='/cdn-cgi/l/email-protection')href=new URL('mailto:'+cfEmail(href.hash.slice(1)));return {title:a.textContent.trim(),href:href.href}}).filter(link=>{if(seen.has(link.href))return false;seen.add(link.href);return true});const emails=links.filter(link=>link.href.startsWith('mailto:')).map(link=>link.href.slice(7));const value={document:documentText,links,contacts:{emails,phones:[],social_profiles:[]}};document.querySelector('#result')?.remove();return value}
window.runTask=runTask;window.appReady=Promise.resolve(true);
</script></body></html>"##;

#[derive(Serialize)]
struct MultiReport {
    format_version: u16,
    status: &'static str,
    scenario: &'static str,
    fixture_blake3: String,
    harness_blake3: String,
    cargo_lock_blake3: String,
    started_at_utc: String,
    os: &'static str,
    architecture: &'static str,
    logical_cpus: Option<usize>,
    chromium: String,
    configuration: MultiConfiguration,
    scopes: Vec<&'static str>,
    fixtures: Vec<FixtureReport>,
}
#[derive(Serialize)]
struct MultiConfiguration {
    iterations: u16,
    warm_calls_per_trial: u16,
    pace_ms_outside_timing: u16,
    operation_timeout_ms: u64,
    warm_browser_pool_reuse: bool,
    tokenizer: &'static str,
}
#[derive(Serialize)]
struct TokenCounts {
    discovery: super::report::Statistics,
    post_call: super::report::Statistics,
    total: super::report::Statistics,
}
#[derive(Serialize)]
struct ContextPair {
    reify: TokenCounts,
    scripted_chromium: TokenCounts,
}
#[derive(Serialize)]
struct StepPair {
    reify_tool_round_trips_per_task: usize,
    scripted_chromium_task_steps: usize,
}
#[derive(Serialize)]
struct CompletionPair {
    reify: bool,
    scripted_chromium: bool,
}
#[derive(Serialize)]
struct FixtureReport {
    fixture: &'static str,
    task: &'static str,
    task_round_trip_steps: StepPair,
    task_completion: CompletionPair,
    output_hash_equality: bool,
    contexts: ContextPair,
    warm_latency_ns: LaneLatency,
    trials: Vec<AppTrial>,
}
#[derive(Serialize)]
struct LaneLatency {
    reify: super::report::Statistics,
    scripted_chromium: super::report::Statistics,
}
#[derive(Serialize)]
struct AppTrial {
    iteration: u16,
    order: [&'static str; 2],
    reify_warm_ns: Vec<u64>,
    scripted_chromium_warm_ns: Vec<u64>,
    reify_output_hashes: Vec<String>,
    scripted_chromium_output_hashes: Vec<String>,
    discovery_tokens: [usize; 2],
    post_call_tokens: [usize; 2],
    verified_reify_steps: u64,
    verified_browser_steps: u64,
}

struct LaneTrial {
    warm_ns: Vec<u64>,
    hashes: Vec<String>,
    first_value: Value,
    discovery_tokens: usize,
    post_call_tokens: usize,
    steps: u64,
}

fn statistics(values: &[u64]) -> Result<super::report::Statistics, CliError> {
    super::report::statistics(values)
}
fn tokens(text: &str, tokenizer: &CoreBPE) -> usize {
    tokenizer.encode_ordinary(text).len()
}
fn canonicalize_origin(value: &mut Value, base: &Url) {
    let origin = base.origin().ascii_serialization();
    if let Some(links) = value.get_mut("links").and_then(Value::as_array_mut) {
        for link in links {
            if let Some(href) = link.get_mut("href")
                && let Some(text) = href.as_str()
                && let Some(suffix) = text.strip_prefix(&origin)
            {
                *href = Value::String(format!("http://fixture.local{suffix}"));
            }
        }
    }
}
fn hash_value_for_fixture(value: &Value, base: &Url) -> Result<String, CliError> {
    let mut canonical = value.clone();
    canonicalize_origin(&mut canonical, base);
    Ok(blake3::hash(&serde_json::to_vec(&canonical)?)
        .to_hex()
        .to_string())
}

fn source_endpoint(tool: &Value) -> &str {
    tool["_meta"]["reify/provenance"]["sourceEndpoint"]
        .as_str()
        .unwrap_or_default()
}
fn find_tool(tools: &[Value], predicate: impl Fn(&Value) -> bool) -> Result<&Value, CliError> {
    let matches: Vec<_> = tools.iter().filter(|tool| predicate(tool)).collect();
    if matches.len() != 1 {
        let names: Vec<_> = tools
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        return Err(failure(format!(
            "multi-app discovery expected one matching tool, found {} (available: {names:?})",
            matches.len()
        )));
    }
    matches
        .first()
        .copied()
        .ok_or_else(|| failure("multi-app discovery tool missing"))
}
fn tool_name(tool: &Value) -> Result<String, CliError> {
    tool["name"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| failure("multi-app tool has no name"))
}
fn rest_arguments(tool: &Value, endpoint: &str) -> Value {
    let mut result = Map::new();
    if let Some(properties) = tool["inputSchema"]["properties"].as_object() {
        for key in properties.keys() {
            let value = match key.as_str() {
                "q" | "term" => json!("notebook"),
                "category" => json!("science"),
                "max_price" => json!("50"),
                "product_id" => json!("12345"),
                "origin" => json!("SFO"),
                "destination" => json!("SEA"),
                "date" => json!("2026-12-15"),
                "flight_id" => json!("731"),
                "body" if endpoint.ends_with("/api/cart") => {
                    json!({"items":[{"sku":"12345","quantity":1}]})
                }
                "body" if endpoint.ends_with("/select") => json!({"seat":"12A"}),
                "body" if endpoint.ends_with("/api/bookings") => json!({
                    "flight":{"id":"731"},
                    "passenger":{"first_name":"Ada","last_name":"Lovelace"}
                }),
                "body" => continue,
                _ => continue,
            };
            result.insert(key.clone(), value);
        }
    }
    Value::Object(result)
}

fn task_tools(app: App, all_tools: &[Value]) -> Result<Vec<(String, Value)>, CliError> {
    match app {
        App::ShopV1 => {
            let search = find_tool(all_tools, |tool| {
                source_endpoint(tool).contains("/api/products/search")
            })?;
            let reviews = find_tool(all_tools, |tool| {
                source_endpoint(tool).contains("/api/products/")
                    && source_endpoint(tool).contains("/reviews")
            })?;
            let cart = find_tool(all_tools, |tool| {
                source_endpoint(tool).ends_with("/api/cart")
            })?;
            Ok([
                (search, "/api/products/search"),
                (reviews, "/api/products/12345/reviews"),
                (cart, "/api/cart"),
            ]
            .into_iter()
            .map(|(tool, endpoint)| {
                let args = rest_arguments(tool, endpoint);
                Ok((tool_name(tool)?, args))
            })
            .collect::<Result<_, CliError>>()?)
        }
        App::TrackerV1 => {
            let discovered: Vec<_> = all_tools
                .iter()
                .filter(|tool| tool["name"].as_str() != Some("reify"))
                .collect();
            if discovered.len() != 2
                || discovered.iter().any(|tool| {
                    tool["name"]
                        .as_str()
                        .is_some_and(|name| name.starts_with("reify_"))
                })
            {
                let names: Vec<_> = all_tools
                    .iter()
                    .filter_map(|tool| tool["name"].as_str())
                    .collect();
                return Err(failure(format!(
                    "tracker GraphQL discovery contains duplicate tools: {names:?}"
                )));
            }
            let query = find_tool(all_tools, |tool| {
                tool["name"]
                    .as_str()
                    .is_some_and(|name| name.contains("search_issues") && !name.contains("reify_"))
                    && tool["inputSchema"]["properties"]["variables"].is_object()
            })?;
            let mutation = find_tool(all_tools, |tool| {
                tool["name"].as_str().is_some_and(|name| {
                    name.contains("update_issue_status") && !name.contains("reify_")
                }) && tool["inputSchema"]["properties"]["variables"].is_object()
            })?;
            Ok(vec![
                (tool_name(query)?, json!({"variables":{"term":"printer"}})),
                (
                    tool_name(mutation)?,
                    json!({"variables":{"id":"ISSUE-7","status":"In Progress"}}),
                ),
            ])
        }
        App::BookingV1 => {
            let macro_tool = find_tool(all_tools, |tool| {
                tool["name"]
                    .as_str()
                    .is_some_and(|name| name.starts_with("workflow_"))
                    && tool["inputSchema"]["properties"].is_object()
            })?;
            Ok(vec![(
                tool_name(macro_tool)?,
                workflow_arguments(macro_tool),
            )])
        }
        App::DocsV1 => {
            let tool = find_tool(all_tools, |tool| tool["name"] == "inspect_page")?;
            Ok(vec![(tool_name(tool)?, json!({}))])
        }
    }
}

fn workflow_arguments(tool: &Value) -> Value {
    let Some(properties) = tool["inputSchema"]["properties"].as_object() else {
        return json!({});
    };
    Value::Object(
        properties
            .iter()
            .map(|(key, schema)| (key.clone(), workflow_value(key, schema)))
            .collect(),
    )
}

fn workflow_value(name: &str, schema: &Value) -> Value {
    if let Some(properties) = schema["properties"].as_object() {
        return Value::Object(
            properties
                .iter()
                .map(|(key, child)| (key.clone(), workflow_value(key, child)))
                .collect(),
        );
    }
    match name {
        "origin" => json!("SFO"),
        "destination" => json!("SEA"),
        "date" => json!("2026-12-15"),
        "seat" => json!("12A"),
        "first_name" => json!("Ada"),
        "last_name" => json!("Lovelace"),
        "flight_id" | "id" => json!("731"),
        _ => match schema["type"].as_str() {
            Some("string") => json!("fixture"),
            Some("integer" | "number") => json!(1),
            Some("boolean") => json!(true),
            _ => Value::Null,
        },
    }
}

#[derive(Debug)]
struct ToolOutput {
    value: Value,
    context: String,
}

async fn call_tool(
    rpc: &Rpc,
    id: &mut u64,
    mount: &str,
    name: &str,
    arguments: Value,
    config: &Configuration,
) -> Result<ToolOutput, CliError> {
    let request_id = *id;
    *id = id.saturating_add(1);
    let result = bounded(
        config,
        "multi-app MCP tool call",
        rpc.request(
            request_id,
            "tools/call",
            json!({"name":name,"arguments":arguments}),
            Some(mount),
        ),
    )
    .await?;
    let content = result["content"]
        .as_array()
        .and_then(|blocks| blocks.first())
        .ok_or_else(|| failure("multi-app tool result contains no content"))?;
    if content["type"] == "json" {
        let value = content
            .get("json")
            .cloned()
            .ok_or_else(|| failure("multi-app JSON content has no value"))?;
        let context = serde_json::to_string(&value)?;
        return Ok(ToolOutput { value, context });
    }
    let text = content["text"]
        .as_str()
        .filter(|_| content["type"] == "text")
        .ok_or_else(|| failure("multi-app tool result contains no text"))?
        .to_owned();
    let value = if let Some((notice, payload)) = text.split_once('\n')
        && notice.starts_with("Reify compacted ")
    {
        json!({
            "partial":true,
            "notice":notice,
            "value":serde_json::from_str::<Value>(payload)
                .map_err(|_| failure("multi-app compacted tool result is invalid JSON"))?
        })
    } else {
        serde_json::from_str(&text).unwrap_or_else(|_| Value::String(text.clone()))
    };
    Ok(ToolOutput {
        value,
        context: text,
    })
}

fn compact_context_value(value: &Value) -> Result<(Value, Option<String>), CliError> {
    const MAX_JSON: usize = 64 * 1024;
    if serde_json::to_vec(value)?.len() <= MAX_JSON {
        return Ok((value.clone(), None));
    }
    for limit in [20, 10, 5, 1, 0] {
        let mut compacted = value.clone();
        let mut omitted = 0usize;
        let mut arrays = 0usize;
        let mut truncated_strings = 0usize;
        compact_arrays(
            &mut compacted,
            limit,
            &mut omitted,
            &mut arrays,
            &mut truncated_strings,
        );
        if omitted == 0 {
            return Ok((value.clone(), None));
        }
        let payload = serde_json::to_string(&compacted)?;
        let string_notice = if truncated_strings == 0 {
            String::new()
        } else {
            format!(" Shortened {truncated_strings} long string values.")
        };
        let notice = format!(
            "Reify compacted {arrays} repetitive arrays for context and omitted {omitted} items.{string_notice} This is a partial result; narrow the query or paginate for more."
        );
        if notice.len().saturating_add(1).saturating_add(payload.len()) <= MAX_JSON {
            return Ok((compacted, Some(notice)));
        }
    }
    Ok((value.clone(), None))
}
fn compact_arrays(
    value: &mut Value,
    limit: usize,
    omitted: &mut usize,
    arrays: &mut usize,
    truncated_strings: &mut usize,
) {
    match value {
        Value::Array(items) => {
            if items.len() > limit && repetitive(items) {
                *omitted = omitted.saturating_add(items.len() - limit);
                *arrays = arrays.saturating_add(1);
                items.truncate(limit);
                for item in items.iter_mut() {
                    truncate_strings(item, truncated_strings);
                }
            }
            for item in items {
                compact_arrays(item, limit, omitted, arrays, truncated_strings);
            }
        }
        Value::Object(fields) => {
            for field in fields.values_mut() {
                compact_arrays(field, limit, omitted, arrays, truncated_strings);
            }
        }
        _ => {}
    }
}
fn repetitive(items: &[Value]) -> bool {
    let Some(first) = items.first() else {
        return false;
    };
    items.iter().skip(1).all(|item| match (first, item) {
        (Value::Object(a), Value::Object(b)) => a.keys().eq(b.keys()),
        _ => std::mem::discriminant(first) == std::mem::discriminant(item),
    })
}
fn truncate_strings(value: &mut Value, count: &mut usize) {
    match value {
        Value::String(text) if text.chars().count() > 160 => {
            let prefix: String = text.chars().take(128).collect();
            *text = format!("{prefix}… [truncated]");
            *count = count.saturating_add(1);
        }
        Value::Array(items) => {
            for item in items {
                truncate_strings(item, count);
            }
        }
        Value::Object(fields) => {
            for field in fields.values_mut() {
                truncate_strings(field, count);
            }
        }
        _ => {}
    }
}

fn assemble_task(app: App, outputs: Vec<ToolOutput>) -> Result<(Value, String), CliError> {
    let values: Vec<_> = outputs.iter().map(|output| output.value.clone()).collect();
    let contexts = outputs
        .iter()
        .map(|output| output.context.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let value = match app {
        App::ShopV1 => json!({
            "search":values.first(),
            "reviews":values.get(1),
            "order":values.get(2)
        }),
        App::TrackerV1 => json!({
            "issue":values.first(),
            "mutation":values.get(1)
        }),
        App::BookingV1 if values.len() == 1 && values[0].get("result").is_some() => {
            json!({"booking":values[0]["result"]})
        }
        App::BookingV1 => json!({
            "search":values.first(),
            "selection":values.get(1),
            "booking":values.get(2)
        }),
        App::DocsV1 => {
            if values
                .first()
                .is_some_and(|value| value.get("document").is_some())
            {
                values[0].clone()
            } else {
                let document = values.first().and_then(Value::as_str).unwrap_or_default();
                let links = values
                    .get(1)
                    .and_then(|value| value.get("links"))
                    .cloned()
                    .unwrap_or_else(|| json!([]));
                let contacts = values.get(2).cloned().unwrap_or_else(|| json!({}));
                json!({"document":document,"links":links,"contacts":contacts})
            }
        }
    };
    Ok((value, contexts))
}

fn normalize_browser_value(app: App, value: Value) -> Result<(Value, String), CliError> {
    if app == App::BookingV1 {
        let normalized = json!({"booking":value.get("booking")});
        return Ok((normalized.clone(), serde_json::to_string(&normalized)?));
    }
    if app != App::ShopV1 {
        return Ok((value.clone(), serde_json::to_string(&value)?));
    }
    let reviews = value
        .get("reviews")
        .cloned()
        .ok_or_else(|| failure("shop task returned no reviews"))?;
    let (compacted, notice) = compact_context_value(&reviews)?;
    let wrapped = match notice {
        Some(notice) => json!({"partial":true,"notice":notice,"value":compacted}),
        None => compacted,
    };
    let mut normalized = value;
    normalized["reviews"] = wrapped;
    let context = serde_json::to_string(&normalized)?;
    Ok((normalized, context))
}

fn task_complete(app: App, value: &Value) -> bool {
    match app {
        App::ShopV1 => {
            value.pointer("/search/items/0/id") == Some(&json!("12345"))
                && value.pointer("/search/items/0/category") == Some(&json!("science"))
                && value["reviews"]["partial"] == true
                && value["reviews"]["value"]["reviews"]
                    .as_array()
                    .is_some_and(|reviews| reviews.len() == 20)
                && value["order"]["order"]["status"] == "accepted"
        }
        App::TrackerV1 => {
            value["issue"]["data"]["searchIssues"][0]["id"] == "ISSUE-7"
                && value["mutation"]["data"]["updateIssueStatus"]["status"] == "In Progress"
        }
        App::BookingV1 => value["booking"]["booking"]["status"] == "confirmed",
        App::DocsV1 => {
            value["document"]
                .as_str()
                .is_some_and(|text| text.contains("Evidence Standards") && text.contains("Methods"))
                && value["links"].as_array().is_some_and(|links| {
                    links.iter().any(|link| {
                        link["href"]
                            .as_str()
                            .is_some_and(|href| href.ends_with("/about"))
                    })
                })
                && value["contacts"]["emails"]
                    .as_array()
                    .is_some_and(|emails| emails.contains(&json!("research@openresearchhub.org")))
        }
    }
}

async fn pace_task(config: &Configuration, app: App) {
    let delay = u64::from(config.pace_ms).saturating_mul(app.task_steps() as u64);
    if delay > 0 {
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
}

async fn run_reify_task(
    app: App,
    base: &Url,
    rpc: &Rpc,
    rpc_id: &mut u64,
    mount: &str,
    planned: &[(String, Value)],
    config: &Configuration,
) -> Result<(Value, String, String), CliError> {
    let mut outputs = Vec::with_capacity(planned.len());
    for (name, args) in planned {
        outputs.push(call_tool(rpc, rpc_id, mount, name, args.clone(), config).await?);
    }
    let (value, context) = assemble_task(app, outputs)?;
    if !task_complete(app, &value) {
        return Err(failure(format!(
            "multi-app Reify task {} returned incomplete output",
            app.id()
        )));
    }
    let hash = hash_value_for_fixture(&value, base)?;
    Ok((value, context, hash))
}

async fn reify_app_trial(
    app: App,
    _iteration: u16,
    probe: &ProbeEngine,
    config: &Configuration,
    tokenizer: &CoreBPE,
) -> Result<LaneTrial, CliError> {
    let fixture = Fixture::start(app).await?;
    let metrics: Arc<Mutex<Option<CompileMetrics>>> = Arc::new(Mutex::new(None));
    let server = ReifyServer::with_builder(Arc::new(CliBuilder {
        probe: Arc::new(probe.clone()),
        synth: Arc::new(SynthEngine::new()),
        timeout: config.timeout(),
        metrics: metrics.clone(),
        slots: Arc::new(tokio::sync::Semaphore::new(2)),
        profiles_enabled: false,
        community_profiles: Arc::default(),
    }));
    let serving = OwnedServer::start(server.router()).await?;
    let result = async {
        let rpc = Rpc::new(
            serving
                .url
                .join("mcp")
                .map_err(|error| failure(error.to_string()))?,
            config.timeout(),
        )?;
        let mounted = bounded(
            config,
            "multi-app cold MCP mount",
            rpc.request(
                1,
                "tools/call",
                json!({
                    "name": "reify",
                    "arguments": {"url": fixture.url(), "goal": app.goal(), "fresh": true}
                }),
                None,
            ),
        )
        .await?;
        let mount = mounted["structuredContent"]["mount"]
            .as_str()
            .ok_or_else(|| failure("multi-app cold mount returned no token"))?;
        let cold_counts = fixture.state.snapshot();
        if cold_counts.get("/").copied().unwrap_or_default() == 0 {
            return Err(failure(format!(
                "multi-app fixture {} recorded no cold root page load",
                app.id()
            )));
        }
        for path in app.expected_endpoints() {
            if cold_counts.get(*path).copied().unwrap_or_default() == 0 {
                return Err(failure(format!(
                    "multi-app fixture {} missing expected cold call to {path}",
                    app.id()
                )));
            }
        }
        let listing = rpc.request(2, "tools/list", json!({}), Some(mount)).await?;
        let all_tools = listing["tools"]
            .as_array()
            .ok_or_else(|| failure("multi-app tools/list returned no tools array"))?;
        let discovery_tokens = tokens(&serde_json::to_string(all_tools)?, tokenizer);
        let planned = task_tools(app, all_tools)?;
        let mut rpc_id = 3u64;

        let before = fixture.state.snapshot();
        let _warmup = run_reify_task(
            app,
            fixture.url(),
            &rpc,
            &mut rpc_id,
            mount,
            &planned,
            config,
        )
        .await?;
        fixture.state.verify_steps(&before, app.warm_endpoints())?;

        let mut warm_ns = Vec::with_capacity(usize::from(config.warm_calls));
        let mut hashes = Vec::with_capacity(usize::from(config.warm_calls));
        let mut first_value = Value::Null;
        let mut post_call_tokens = 0usize;
        let mut verified_steps = 0u64;
        for call_index in 0..config.warm_calls {
            pace_task(config, app).await;
            let before = fixture.state.snapshot();
            let started = Instant::now();
            let (value, context, hash) = run_reify_task(
                app,
                fixture.url(),
                &rpc,
                &mut rpc_id,
                mount,
                &planned,
                config,
            )
            .await?;
            let elapsed = u64::try_from(started.elapsed().as_nanos())
                .map_err(|_| failure("multi-app duration exceeds report range"))?;
            fixture.state.verify_steps(&before, app.warm_endpoints())?;
            if call_index == 0 {
                first_value = value;
            }
            warm_ns.push(elapsed);
            hashes.push(hash);
            post_call_tokens = tokens(&context, tokenizer);
            verified_steps = verified_steps.saturating_add(planned.len() as u64);
        }
        Ok(LaneTrial {
            warm_ns,
            hashes,
            first_value,
            discovery_tokens,
            post_call_tokens,
            steps: verified_steps,
        })
    }
    .await;
    let result = finish(result, serving.close().await);
    finish(result, fixture.server.close().await)
}

async fn run_browser_task(
    app: App,
    base: &Url,
    browser: &Browser,
) -> Result<(Value, String, String), CliError> {
    let expr = match app {
        App::ShopV1 | App::TrackerV1 => "window.runTask(false)",
        App::BookingV1 | App::DocsV1 => "window.runTask()",
    };
    let raw_value = browser.evaluate(expr).await?;
    let raw_context = serde_json::to_string(&raw_value)?;
    let (normalized, _normalized_context) = normalize_browser_value(app, raw_value)?;
    if !task_complete(app, &normalized) {
        return Err(failure(format!(
            "multi-app scripted Chromium task {} returned incomplete output",
            app.id()
        )));
    }
    let hash = hash_value_for_fixture(&normalized, base)?;
    Ok((normalized, raw_context, hash))
}

async fn browser_app_trial(
    app: App,
    binary: &FsPath,
    config: &Configuration,
    tokenizer: &CoreBPE,
) -> Result<(LaneTrial, String), CliError> {
    let fixture = Fixture::start(app).await?;
    let result = async {
        let browser = bounded(
            config,
            "multi-app cold browser readiness",
            Browser::open_app(binary, fixture.url()),
        )
        .await?;
        let version = browser.version().await?;
        let discovery_context = browser.context().await?;
        let discovery_tokens = tokens(&discovery_context, tokenizer);

        let warm_expected = match app {
            App::DocsV1 => &[][..],
            _ => app.warm_endpoints(),
        };

        let before = fixture.state.snapshot();
        let _warmup = bounded(
            config,
            "multi-app browser warmup",
            run_browser_task(app, fixture.url(), &browser),
        )
        .await?;
        fixture.state.verify_steps(&before, warm_expected)?;

        let mut warm_ns = Vec::with_capacity(usize::from(config.warm_calls));
        let mut hashes = Vec::with_capacity(usize::from(config.warm_calls));
        let mut first_value = Value::Null;
        let mut post_call_tokens = 0usize;
        let mut verified_steps = 0u64;
        for call_index in 0..config.warm_calls {
            pace_task(config, app).await;
            let before = fixture.state.snapshot();
            let started = Instant::now();
            let (value, raw_context, hash) = bounded(
                config,
                "multi-app warm browser task",
                run_browser_task(app, fixture.url(), &browser),
            )
            .await?;
            let elapsed = u64::try_from(started.elapsed().as_nanos())
                .map_err(|_| failure("multi-app duration exceeds report range"))?;
            fixture.state.verify_steps(&before, warm_expected)?;
            if call_index == 0 {
                first_value = value;
            }
            warm_ns.push(elapsed);
            hashes.push(hash);
            post_call_tokens = tokens(&raw_context, tokenizer);
            verified_steps = verified_steps.saturating_add(app.task_steps() as u64);
        }
        Ok((
            LaneTrial {
                warm_ns,
                hashes,
                first_value,
                discovery_tokens,
                post_call_tokens,
                steps: verified_steps,
            },
            version,
        ))
    }
    .await;
    finish(result, fixture.server.close().await)
}

impl MultiReport {
    fn render(&self, format: BenchFormat) -> Result<String, CliError> {
        match format {
            BenchFormat::Json => Ok(format!("{}\n", serde_json::to_string_pretty(self)?)),
            BenchFormat::Markdown => Ok(self.markdown()),
        }
    }

    fn markdown(&self) -> String {
        let ms = |ns: u64| format!("{:.3}", ns as f64 / 1_000_000.0);
        let mut text = format!(
            "# Reify multi-app evaluation\n\nScenario `{}`; harness BLAKE3 `{}`.\n\n{}; {}/{}; {} logical CPUs.\n\n{} alternating trials per app, {} warm tasks per trial, {} ms per-step pacing outside timing.\n\n| Fixture | Task | Complete (Reify / DOM) | Output match | Round trips (Reify / DOM) | Reify total tokens (p50) | DOM total tokens (p50) | Reify warm p50 / p95 (ms) | DOM warm p50 / p95 (ms) |\n| --- | --- | :---: | :---: | :---: | ---: | ---: | ---: | ---: |\n",
            self.scenario,
            self.harness_blake3,
            self.chromium,
            self.os,
            self.architecture,
            self.logical_cpus
                .map(|n| n.to_string())
                .unwrap_or_else(|| "unknown".into()),
            self.configuration.iterations,
            self.configuration.warm_calls_per_trial,
            self.configuration.pace_ms_outside_timing,
        );
        for f in &self.fixtures {
            text.push_str(&format!(
                "| `{}` | {} | {} / {} | {} | {} / {} | {} ({} disc + {} post) | {} ({} disc + {} post) | {} / {} | {} / {} |\n",
                f.fixture,
                f.task,
                f.task_completion.reify,
                f.task_completion.scripted_chromium,
                f.output_hash_equality,
                f.task_round_trip_steps.reify_tool_round_trips_per_task,
                f.task_round_trip_steps.scripted_chromium_task_steps,
                f.contexts.reify.total.p50,
                f.contexts.reify.discovery.p50,
                f.contexts.reify.post_call.p50,
                f.contexts.scripted_chromium.total.p50,
                f.contexts.scripted_chromium.discovery.p50,
                f.contexts.scripted_chromium.post_call.p50,
                ms(f.warm_latency_ns.reify.p50),
                ms(f.warm_latency_ns.reify.p95),
                ms(f.warm_latency_ns.scripted_chromium.p50),
                ms(f.warm_latency_ns.scripted_chromium.p95),
            ));
        }
        text.push_str("\n## Scope and interpretation\n\n");
        for scope in &self.scopes {
            text.push_str(&format!("- {scope}\n"));
        }
        text
    }
}

pub(super) async fn run(
    args: &BenchArgs,
    binary: Option<&FsPath>,
    timeout: Duration,
) -> Result<String, CliError> {
    let config = Configuration::new(args, timeout)?;
    ensure_output_absent(args.output_dir.as_deref())?;
    if std::env::var_os("REIFY_BRIDGE_TOKEN").is_some() {
        return Err(failure(
            "reify bench requires REIFY_BRIDGE_TOKEN to be unset for an isolated fixture",
        ));
    }
    let binary: PathBuf = match binary {
        Some(binary) => process::discover_in(Some(binary), None, None)?,
        None => process::discover()?,
    };
    let started_at_utc = chrono::Utc::now().to_rfc3339();
    let tokenizer = tiktoken_rs::cl100k_base().map_err(|error| {
        failure(format!(
            "benchmark tokenizer initialization failed: {error}"
        ))
    })?;

    let probe = benchmark_probe(&binary);
    let result = async {
    let mut chromium: Option<String> = None;
    let mut fixture_reports = Vec::with_capacity(App::ALL.len());

    for app in App::ALL {
        let mut trials = Vec::with_capacity(usize::from(config.iterations));
        let mut all_reify_ns = Vec::new();
        let mut all_browser_ns = Vec::new();
        let mut reify_disc = Vec::new();
        let mut reify_post = Vec::new();
        let mut reify_total = Vec::new();
        let mut browser_disc = Vec::new();
        let mut browser_post = Vec::new();
        let mut browser_total = Vec::new();
        let output_hash_equality = true;

        for iteration in 1..=config.iterations {
            let (reify, (browser, version), order) = if iteration % 2 == 1 {
                let reify = reify_app_trial(app, iteration, &probe, &config, &tokenizer).await?;
                let browser = browser_app_trial(app, &binary, &config, &tokenizer).await?;
                (reify, browser, ["reify", "browser"])
            } else {
                let browser = browser_app_trial(app, &binary, &config, &tokenizer).await?;
                let reify = reify_app_trial(app, iteration, &probe, &config, &tokenizer).await?;
                (reify, browser, ["browser", "reify"])
            };
            if chromium.as_ref().is_some_and(|prev| prev != &version) {
                return Err(failure("benchmark Chromium version changed between trials"));
            }
            chromium = Some(version);
            if reify.hashes != browser.hashes {
                return Err(failure(format!(
                    "multi-app fixture {} output hashes differed between Reify ({}) and Chromium ({})",
                    app.id(),
                    reify.first_value,
                    browser.first_value
                )));
            }
            all_reify_ns.extend_from_slice(&reify.warm_ns);
            all_browser_ns.extend_from_slice(&browser.warm_ns);
            reify_disc.push(reify.discovery_tokens as u64);
            reify_post.push(reify.post_call_tokens as u64);
            reify_total.push((reify.discovery_tokens + reify.post_call_tokens) as u64);
            browser_disc.push(browser.discovery_tokens as u64);
            browser_post.push(browser.post_call_tokens as u64);
            browser_total.push((browser.discovery_tokens + browser.post_call_tokens) as u64);

            trials.push(AppTrial {
                iteration,
                order,
                reify_warm_ns: reify.warm_ns,
                scripted_chromium_warm_ns: browser.warm_ns,
                reify_output_hashes: reify.hashes,
                scripted_chromium_output_hashes: browser.hashes,
                discovery_tokens: [reify.discovery_tokens, browser.discovery_tokens],
                post_call_tokens: [reify.post_call_tokens, browser.post_call_tokens],
                verified_reify_steps: reify.steps,
                verified_browser_steps: browser.steps,
            });
        }
        fixture_reports.push(FixtureReport {
            fixture: app.id(),
            task: app.goal(),
            task_round_trip_steps: StepPair {
                reify_tool_round_trips_per_task: match app {
                    App::ShopV1 => 3,
                    App::TrackerV1 => 2,
                    App::BookingV1 | App::DocsV1 => 1,
                },
                scripted_chromium_task_steps: app.task_steps(),
            },
            task_completion: CompletionPair {
                reify: true,
                scripted_chromium: true,
            },
            output_hash_equality,
            contexts: ContextPair {
                reify: TokenCounts {
                    discovery: statistics(&reify_disc)?,
                    post_call: statistics(&reify_post)?,
                    total: statistics(&reify_total)?,
                },
                scripted_chromium: TokenCounts {
                    discovery: statistics(&browser_disc)?,
                    post_call: statistics(&browser_post)?,
                    total: statistics(&browser_total)?,
                },
            },
            warm_latency_ns: LaneLatency {
                reify: statistics(&all_reify_ns)?,
                scripted_chromium: statistics(&all_browser_ns)?,
            },
            trials,
        });
    }

    let report = MultiReport {
        format_version: 1,
        status: "complete",
        scenario: "multi-app-v1",
        fixture_blake3: digest(&[SHOP_HTML, TRACKER_HTML, BOOKING_HTML, DOCS_HTML]),
        harness_blake3: digest(&[
            include_str!("mod.rs"),
            include_str!("multi_app.rs"),
            include_str!("browser.rs"),
            include_str!("report.rs"),
        ]),
        cargo_lock_blake3: blake3::hash(include_bytes!("../../../../../Cargo.lock"))
            .to_hex()
            .to_string(),
        started_at_utc,
        os: std::env::consts::OS,
        architecture: std::env::consts::ARCH,
        logical_cpus: std::thread::available_parallelism().ok().map(|v| v.get()),
        chromium: chromium.ok_or_else(|| failure("multi-app benchmark has no browser version"))?,
        configuration: MultiConfiguration {
            iterations: config.iterations,
            warm_calls_per_trial: config.warm_calls,
            pace_ms_outside_timing: config.pace_ms,
            operation_timeout_ms: config.operation_timeout_ms,
            warm_browser_pool_reuse: true,
            tokenizer: "cl100k_base/ordinary (tiktoken-rs 0.12.1)",
        },
        scopes: vec![
            "Four isolated loopback application fixtures (shop-v1 REST + array compaction + cart mutation, tracker-v1 GraphQL introspection + query + mutation, booking-v1 multi-step flight workflow, docs-v1 static HTML + Cloudflare XOR email fallback). No external internet or LLM calls.",
            "The serialized warm browser pool is reused across Reify discovery trials; every probe uses a new incognito context, and the pool is released and reaped after the suite. Browser baseline processes are dropped after each trial and reaped at suite cleanup.",
            "Reify counts compact tools/list discovery tokens plus exact compacted post-call MCP content tokens; Scripted Chromium counts rendered body HTML (script/style stripped) plus raw returned JSON/extraction output tokens.",
            "Output hash equality compares Reify's normalized task output (with bounded repetitive-array compaction on shop-v1) against the identically normalized Chromium task output.",
        ],
        fixtures: fixture_reports,
    };

    let output = report.render(args.format)?;
    if let Some(path) = &args.output_dir {
        let json = report.render(BenchFormat::Json)?;
        let markdown = report.render(BenchFormat::Markdown)?;
        std::fs::create_dir(path)?;
        std::fs::write(path.join("report.json"), json)?;
        std::fs::write(path.join("report.md"), markdown)?;
    }
    Ok(output)
    }
    .await;
    drop(probe);
    finish(result, cleanup_browsers().await)
}
