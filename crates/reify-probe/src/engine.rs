//! Per-probe orchestration with bounded capture and concurrent response body reads.
use crate::{
    action,
    auth::{AuthExtractor, browser_cookies},
    cdp::{CdpClient, CdpEvent},
    failure, filter, metadata,
    process::{BrowserLease, BrowserPool, ChromiumLaunchOptions, ChromiumProcess},
    ssr::SsrProbe,
};
use base64::Engine as _;
use chrono::Utc;
use futures_util::{StreamExt, stream::FuturesUnordered};
use reify_core::{
    ReifyError,
    domain::{AuthContext, CapturedFrame, ResourceType, SiteType, Target},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use url::Url;
use uuid::Uuid;

const MAX_FRAMES: usize = 512;
const MAX_BODY: usize = 1024 * 1024;
const MAX_RENDERED_HTML: usize = 512 * 1024;
const NETWORK_QUIET_WINDOW: Duration = Duration::from_millis(200);
const DEBOUNCED_SEARCH_QUIET_WINDOW: Duration = Duration::from_millis(450);
const DEBOUNCED_SEARCH_CAP: Duration = Duration::from_millis(1500);
const NAVIGATION_CAP: Duration = Duration::from_secs(10);
const NAVIGATION_INITIALIZATION_GRACE: Duration = Duration::from_secs(5);
const DOM_READY_FORM: &str = r#"new Promise(resolve=>{
 const ready=()=>resolve(!!document.querySelector('form input[type=search], form input[name=q], form input[name=query], form [role=searchbox], form [role=combobox]'));
 if(document.readyState==='loading')document.addEventListener('DOMContentLoaded',ready,{once:true});
 else ready();
})"#;
const RENDERED_DOM_SNAPSHOT: &str = r#"(()=>{
 const root=document.documentElement;
 if(!root)return {url:location.href,title:document.title,links:[],html:''};
 const blocked=new Set(['script','style','template','svg','noscript']);
 const voidTags=new Set(['area','base','br','col','embed','hr','img','input','link','meta','param','source','track','wbr']);
 const encoder=new TextEncoder();
 const maxNodes=16384,maxDepth=48;
 let nodes=0,remaining=524288;
 const links=[];
 const bytes=value=>encoder.encode(value).length;
 const escapeText=value=>value.replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;');
 const escapeAttribute=value=>escapeText(value).replace(/"/g,'&quot;');
 const visuallyHidden=element=>{
  const style=getComputedStyle(element);
  if(style.display==='none'||style.visibility==='hidden'||style.visibility==='collapse'||Number(style.opacity)<=0)return true;
  if((style.position==='absolute'||style.position==='fixed')&&(parseFloat(style.left)<=-1000||parseFloat(style.top)<=-1000))return true;
  const clipPath=style.clipPath.replace(/\s/g,'').toLowerCase();
  if(clipPath==='inset(50%)'||clipPath==='inset(100%)'||clipPath==='circle(0)'||clipPath.startsWith('circle(0px'))return true;
  const clipped=style.clip.replace(/\s/g,'').toLowerCase()==='rect(0px,0px,0px,0px)';
  return clipped
   ||((style.position==='absolute'||style.position==='fixed')&&[style.width,style.height].every(value=>parseFloat(value)>=0&&parseFloat(value)<=1)&&(style.overflow==='hidden'||style.overflow==='clip'));
 };
 const copy=(source,depth)=>{
  if(depth>maxDepth||nodes>=maxNodes||remaining<=0)return '';
  nodes++;
  if(source.nodeType===Node.TEXT_NODE){
   let length=source.data.length;
   let text=escapeText(source.data);
   if(bytes(text)>remaining){
    let low=0,high=length;
    while(low<high){
     const middle=Math.ceil((low+high)/2);
     if(bytes(escapeText(source.data.slice(0,middle)))<=remaining)low=middle;
     else high=middle-1;
    }
    length=low;
    if(length>0&&/[\uD800-\uDBFF]$/.test(source.data.slice(0,length)))length--;
    text=escapeText(source.data.slice(0,length));
   }
   remaining-=bytes(text);
   return text;
  }
  if(source.nodeType!==Node.ELEMENT_NODE)return '';
  const tag=source.localName.toLowerCase();
  if(blocked.has(tag)||source.namespaceURI==='http://www.w3.org/2000/svg'||source.hasAttribute('hidden')||(source.getAttribute('aria-hidden')||'').toLowerCase()==='true'||visuallyHidden(source))return '';
  const baseCost=bytes(`<${tag}>`)+(voidTags.has(tag)?0:bytes(`</${tag}>`));
  if(baseCost>remaining)return '';
  remaining-=baseCost;
  let attributes='';
  for(const attr of Array.from(source.attributes)){
   const name=attr.name.toLowerCase();
   if(name==='value'||name==='selected'||name==='is'||name.startsWith('on'))continue;
   const rendered=` ${name}="${escapeAttribute(attr.value)}"`;
   const cost=bytes(rendered);
   if(cost>remaining)continue;
   remaining-=cost;
   attributes+=rendered;
  }
  const opening=`<${tag}${attributes}>`;
  const closing=voidTags.has(tag)?'':`</${tag}>`;
  if(tag==='a'){
   const href=source.getAttribute('href');
   if(href)try{links.push(new URL(href,location.href).href)}catch{}
  }
  if(voidTags.has(tag))return opening;
  let children;
  if(source.shadowRoot)children=source.shadowRoot.childNodes;
  else if(tag==='slot'){
   const assigned=source.assignedNodes({flatten:true});
   children=assigned.length?assigned:source.childNodes;
  }else if(tag==='textarea')children=[];
  else children=source.childNodes;
  let content='';
  for(const child of Array.from(children)){
   content+=copy(child,depth+1);
   if(nodes>=maxNodes||remaining<=0)break;
  }
  return opening+content+closing;
 };
 const html=copy(root,0);
 return {url:location.href,title:document.title,links:links.slice(0,512),html};
})()"#;
type PendingBody = ((u64, String), CapturedFrame);

#[cfg(test)]
mod discovery_controls_tests;
#[cfg(test)]
mod metadata_tests;
#[cfg(test)]
mod search_tests;
#[cfg(test)]
mod tenant_tests;
/// Bounded DOM snapshot captured after browser execution for CSR fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedDocument {
    /// Final page URL associated with the rendered DOM snapshot.
    pub url: Url,
    /// Sanitized outer HTML bounded to `MAX_RENDERED_HTML` UTF-8 bytes.
    pub html: Arc<str>,
}
/// Browser work attributable to one probe call, including connection recovery.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct ProbeDiagnostics {
    /// Successful browser launches acquired by this call, pooled or unpooled.
    pub browser_launches: u32,
    /// Acquisitions of an existing pooled process, even if connection later fails.
    pub browser_reuses: u32,
}
impl ProbeDiagnostics {
    fn record_acquisition(&mut self, launched: bool) {
        if launched {
            self.browser_launches += 1;
        } else {
            self.browser_reuses += 1;
        }
    }
}
/// Result of one isolated navigation and network observation window.
pub struct ProbeOutput {
    /// Candidate high-value internal links from the landing document.
    pub document_links: Vec<Url>,
    /// Successfully fetched static pages from the bounded parallel crawl.
    pub documents: Vec<Url>,
    /// Completed API exchanges or derived SSR snapshots, in source order.
    pub frames: Vec<CapturedFrame>,
    /// Scoped credentials, never logged.
    pub auth: AuthContext,
    /// URL obtained from the page after navigation/redirects.
    pub final_url: Url,
    /// Document title if nonempty.
    pub page_title: Option<String>,
    /// Post-render DOM HTML snapshot from Chromium for CSR document fallback.
    pub rendered_document: Option<RenderedDocument>,
    /// Elapsed wall time, including startup and extraction.
    pub duration_ms: u64,
}
impl ProbeOutput {
    /// Classify the page from the frames retained by the probe.
    pub fn site_type(&self) -> SiteType {
        if self.frames.iter().any(|frame| !frame.is_ssr_projection()) {
            SiteType::DynamicApplication
        } else {
            SiteType::StaticDocument
        }
    }
}
/// Cloneable configuration with a cookie-free HTTP pool. Browser fallback owns
/// separate process/profile resources by default, or can share a bounded process
/// while each probe uses a fresh browser context.
#[derive(Default, Clone)]
pub struct ProbeEngine {
    chromium: ChromiumLaunchOptions,
    pool: Option<BrowserPool>,
    ssr: SsrProbe,
    initial_auth: Option<AuthContext>,
    tenant: reify_core::tenant::TenantContext,
    deep: bool,
}
impl ProbeEngine {
    /// Use automatic Chromium discovery.
    pub fn new() -> Self {
        Self::default()
    }
    /// Use an explicit executable, useful for deployment and integration tests.
    pub fn with_chromium(binary: impl Into<PathBuf>) -> Self {
        Self::with_chromium_options(ChromiumLaunchOptions {
            executable: Some(binary.into()),
            ..ChromiumLaunchOptions::default()
        })
    }
    /// Use explicit launch options, retained unchanged by pooling and tenant binding.
    pub fn with_chromium_options(options: ChromiumLaunchOptions) -> Self {
        Self {
            chromium: options,
            pool: None,
            ssr: SsrProbe::default(),
            initial_auth: None,
            tenant: Default::default(),
            deep: false,
        }
    }
    /// Borrow the explicit executable override without discovering or launching Chromium.
    pub fn chromium_override(&self) -> Option<&Path> {
        self.chromium.executable.as_deref()
    }
    /// Borrow the complete managed Chromium launch configuration.
    pub fn chromium_options(&self) -> &ChromiumLaunchOptions {
        &self.chromium
    }
    /// Reuse one serialized Chromium process, recycling it after the given
    /// number of probes or the idle timeout. Every probe still gets a new
    /// incognito browser context. A zero idle timeout disables reuse between
    /// probes.
    pub fn with_pool(mut self, max_probes_per_browser: NonZeroUsize, idle_ttl: Duration) -> Self {
        self.pool = Some(BrowserPool::new(
            self.chromium.clone(),
            max_probes_per_browser,
            idle_ttl,
        ));
        self
    }
    /// Enable bounded depth-one discovery of high-signal same-origin subpages.
    pub fn with_deep(mut self, enabled: bool) -> Self {
        self.deep = enabled;
        self
    }
    /// Bind companion lookup to this execution identity. Each navigation still
    /// owns a fresh browser profile; inherited seed credentials are discarded.
    pub fn for_tenant(&self, tenant: reify_core::tenant::TenantContext) -> Self {
        Self {
            tenant,
            initial_auth: None,
            ..self.clone()
        }
    }
    /// Read-only goals first look for SSR state or a static document with a bounded HTTP request.
    /// Observe Chromium through page load and a short network-quiet window.
    /// One deadline covers both paths. SSR gets at most 500ms or a quarter of
    /// the budget, leaving time for browser fallback.
    pub async fn probe(
        &self,
        target: &Target,
        timeout: Duration,
    ) -> Result<ProbeOutput, ReifyError> {
        self.probe_with_diagnostics(target, timeout)
            .await
            .map(|(output, _)| output)
    }
    /// Probe with per-call browser acquisitions. SSR-only probes report zero work.
    /// Counts include both acquisitions when a failed CDP connection is replaced.
    pub async fn probe_with_diagnostics(
        &self,
        target: &Target,
        timeout: Duration,
    ) -> Result<(ProbeOutput, ProbeDiagnostics), ReifyError> {
        if let Some(bridge) = reify_bridge::BridgeClient::from_env_for_tenant(&self.tenant)? {
            let started = Instant::now();
            let initial_auth = tokio::time::timeout(timeout, bridge.auth_for(&target.url))
                .await
                .map_err(|_| failure("probe", "deadline exceeded"))??;
            let configured = Self {
                initial_auth,
                ..self.clone()
            };
            let remaining = timeout
                .checked_sub(started.elapsed())
                .ok_or_else(|| failure("probe", "deadline exceeded"))?;
            let (mut output, diagnostics) = configured
                .probe_with_ssr(target, remaining, configured.ssr.probe(target))
                .await?;
            output.duration_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
            return Ok((output, diagnostics));
        }
        self.probe_with_ssr(target, timeout, self.ssr.probe(target))
            .await
    }
    async fn probe_with_ssr(
        &self,
        target: &Target,
        timeout: Duration,
        fast_path: impl std::future::Future<Output = Option<ProbeOutput>>,
    ) -> Result<(ProbeOutput, ProbeDiagnostics), ReifyError> {
        if timeout.is_zero() {
            return Err(failure("probe", "deadline exceeded"));
        }
        Target::from_url_with_allowed_api_hosts(
            target.url.clone(),
            target.goal.clone(),
            target.allowed_api_hosts.clone(),
        )?;
        let started = Instant::now();
        tokio::time::timeout(timeout, async {
            let mut diagnostics = ProbeDiagnostics::default();
            let budget = (timeout / 4).min(Duration::from_millis(500));
            let mut output = if self.initial_auth.is_some()
                || crate::mutation::requested(target.goal.as_deref())
            {
                self.run(target, &mut diagnostics).await?
            } else {
                match tokio::time::timeout(budget, fast_path).await {
                    Ok(Some(output)) => output,
                    _ => self.run(target, &mut diagnostics).await?,
                }
            };
            if output.site_type() == SiteType::StaticDocument
                && output.auth.to_headers()?.is_empty()
                && let Some(budget) = timeout
                    .checked_sub(started.elapsed())
                    .and_then(|remaining| remaining.checked_sub(Duration::from_millis(10)))
            {
                output.documents = if self.deep {
                    let discovery = crate::crawl::discover_deep_with_hosts(
                        self.ssr.clone(),
                        &output,
                        budget,
                        target,
                    )
                    .await;
                    let remaining = MAX_FRAMES.saturating_sub(output.frames.len());
                    output
                        .frames
                        .extend(discovery.specs.into_iter().take(remaining));
                    discovery.documents
                } else {
                    crate::crawl::discover_with_hosts(
                        self.ssr.clone(),
                        &output,
                        budget,
                        &target.allowed_api_hosts,
                    )
                    .await
                };
            }
            output.duration_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
            Ok((output, diagnostics))
        })
        .await
        .map_err(|_| failure("probe", "deadline exceeded"))?
    }
    async fn run(
        &self,
        target: &Target,
        diagnostics: &mut ProbeDiagnostics,
    ) -> Result<ProbeOutput, ReifyError> {
        let started = Instant::now();
        let mut lease = match &self.pool {
            Some(pool) => {
                let lease = pool.acquire().await?;
                diagnostics.record_acquisition(lease.launched());
                Some(lease)
            }
            None => None,
        };
        let process = if lease.is_none() {
            let process = ChromiumProcess::launch_with_options(self.chromium.clone()).await?;
            diagnostics.record_acquisition(true);
            Some(process)
        } else {
            None
        };
        let port = lease
            .as_ref()
            .map(BrowserLease::endpoint)
            .transpose()?
            .or_else(|| process.as_ref().map(ChromiumProcess::endpoint))
            .and_then(url::Url::port)
            .ok_or_else(|| failure("DevTools", "missing port"))?;
        let mut connected = CdpClient::discover_for_probe(port).await;
        if connected.is_err()
            && let Some(failed_lease) = lease.take()
        {
            let mut failed_lease = failed_lease;
            failed_lease.invalidate();
            drop(failed_lease);
            let pool = self
                .pool
                .as_ref()
                .ok_or_else(|| failure("browser pool", "missing pool during recovery"))?;
            let replacement = pool.acquire().await?;
            diagnostics.record_acquisition(replacement.launched());
            let replacement_port = replacement
                .endpoint()?
                .port()
                .ok_or_else(|| failure("DevTools", "missing port"))?;
            connected = CdpClient::discover_for_probe(replacement_port).await;
            lease = Some(replacement);
        }
        if connected.is_err()
            && let Some(lease) = &mut lease
        {
            lease.invalidate();
        }
        let mut cdp = connected?;
        let mut events = cdp
            .take_events()
            .ok_or_else(|| failure("CDP events", "already consumed"))?;
        if let Some(lease) = &mut lease {
            lease.context_opening();
        }
        let context = cdp
            .command("Target.createBrowserContext", json!({}), None)
            .await?;
        let context_id = context["browserContextId"]
            .as_str()
            .ok_or_else(|| failure("create browser context", "missing browserContextId"))?
            .to_owned();
        let result = self
            .run_in_context(target, &cdp, &mut events, &context_id)
            .await;
        let disposed = cdp
            .command(
                "Target.disposeBrowserContext",
                json!({"browserContextId":context_id}),
                None,
            )
            .await;
        match disposed {
            Ok(_) => {
                if let Some(lease) = &mut lease {
                    lease.context_disposed();
                }
            }
            Err(error) => {
                if let Some(lease) = &mut lease {
                    lease.invalidate();
                }
                if result.is_ok() {
                    return Err(error);
                }
            }
        }
        result.map(|mut output| {
            output.duration_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
            output
        })
    }

    async fn run_in_context(
        &self,
        target: &Target,
        cdp: &CdpClient,
        events: &mut tokio::sync::mpsc::Receiver<CdpEvent>,
        context_id: &str,
    ) -> Result<ProbeOutput, ReifyError> {
        let created = cdp
            .command(
                "Target.createTarget",
                json!({"url":"about:blank","browserContextId":context_id}),
                None,
            )
            .await?;
        let target_id = created["targetId"]
            .as_str()
            .ok_or_else(|| failure("create page", "missing targetId"))?
            .to_owned();
        let attached = cdp
            .command(
                "Target.attachToTarget",
                json!({"targetId":target_id,"flatten":true}),
                None,
            )
            .await?;
        let session = attached["sessionId"]
            .as_str()
            .ok_or_else(|| failure("attach page", "missing sessionId"))?
            .to_owned();
        tokio::try_join!(
            cdp.command("Page.enable",json!({}),Some(&session)),
            cdp.command("Runtime.enable",json!({}),Some(&session)),
            cdp.command("Network.enable",json!({"maxPostDataSize":MAX_BODY,"maxResourceBufferSize":MAX_BODY,"maxTotalBufferSize":16*MAX_BODY}),Some(&session))
        )?;
        cdp.command(
            "Network.setBlockedURLs",
            json!({"urls":filter::blocked_urls(false)}),
            Some(&session),
        )
        .await?;
        let fetch_patterns = if target.allowed_api_hosts.is_empty() {
            json!([
                {"urlPattern":"*","resourceType":"Image","requestStage":"Request"},
                {"urlPattern":"*","resourceType":"Media","requestStage":"Request"},
                {"urlPattern":"*","resourceType":"Font","requestStage":"Request"}
            ])
        } else {
            cdp.command(
                "Network.setBypassServiceWorker",
                json!({"bypass":true}),
                Some(&session),
            )
            .await?;
            cdp.command(
                "Network.setCacheDisabled",
                json!({"cacheDisabled":true}),
                Some(&session),
            )
            .await?;
            json!([{"urlPattern":"*","requestStage":"Request"}])
        };
        cdp.command(
            "Fetch.enable",
            json!({"patterns":fetch_patterns}),
            Some(&session),
        )
        .await?;
        if let Some(auth) = &self.initial_auth {
            let headers = auth.to_headers()?;
            if let Some(cookie) = headers.get("cookie").and_then(|value| value.to_str().ok()) {
                let mut seen = std::collections::HashSet::new();
                let cookies: Vec<_> = cookie
                    .split(';')
                    .filter_map(|pair| {
                        let (name, value) = pair.trim().split_once('=')?;
                        if !seen.insert(name) {
                            return None;
                        }
                        let mut cookie = json!({"name":name,"value":value,
                        "url":format!("{}/", target.url.origin().ascii_serialization()),
                        "secure":target.url.scheme() == "https"});
                        if let Some(expiry) = auth.expires_at {
                            cookie["expires"] = json!(expiry.timestamp());
                        }
                        Some(cookie)
                    })
                    .collect();
                cdp.command(
                    "Network.setCookies",
                    json!({"cookies":cookies}),
                    Some(&session),
                )
                .await?;
            }
            if let Some(agent) = headers
                .get("user-agent")
                .and_then(|value| value.to_str().ok())
            {
                cdp.command(
                    "Network.setUserAgentOverride",
                    json!({"userAgent":agent}),
                    Some(&session),
                )
                .await?;
            }
        }
        let mut capture = Capture::for_target(target)?;
        let navigation_deadline = tokio::time::Instant::now() + NAVIGATION_CAP;
        let navigate = async {
            let navigation = cdp
                .command_with_deadline(
                    "Page.navigate",
                    json!({"url":target.url.as_str()}),
                    Some(&session),
                    navigation_deadline,
                )
                .await
                .map_err(|error| failure("page navigation", error))?;
            if let Some(error) = navigation
                .get("errorText")
                .and_then(Value::as_str)
                .filter(|error| !error.is_empty())
            {
                return Err(failure("page navigation", classify_navigation_error(error)));
            }
            Ok(())
        };
        // Request interception must be serviced while navigation is committing.
        tokio::try_join!(
            navigate,
            capture.observe(
                cdp,
                &session,
                &target.url,
                events,
                Some(navigation_deadline)
            )
        )?;
        if crate::mutation::requested(target.goal.as_deref()) {
            for frame in crate::mutation::inspect(cdp, &session, &target.url).await? {
                if capture.next >= MAX_FRAMES as u64 {
                    break;
                }
                capture.completed.push((capture.next, frame));
                capture.next += 1;
            }
        }
        let document_goal = target.is_document_goal();
        let needs_action = capture.completed.is_empty()
            || action::is_interactive(target.goal.as_deref())
            || target
                .goal
                .as_deref()
                .is_some_and(|goal| !capture.matches_goal(goal));
        if !document_goal && (needs_action || !capture.graphql_endpoints().is_empty()) {
            let page = cdp
                .command(
                    "Runtime.evaluate",
                    json!({"expression":"location.href","returnByValue":true}),
                    Some(&session),
                )
                .await?;
            let page = page["result"]["value"]
                .as_str()
                .and_then(|s| Url::parse(s).ok())
                .ok_or_else(|| failure("discovery", "missing page URL"))?;
            capture.discovery = Some(crate::discovery::Discovery::new_with_allowed_api_hosts(
                page,
                action::probe_term(target.goal.as_deref()),
                target.allowed_api_hosts.clone(),
            ));
            // Event handlers are untrusted too. Pause their requests before any
            // bytes leave the browser, not merely before retaining a capture.
            cdp.command(
                "Fetch.enable",
                json!({"patterns":[{"urlPattern":"*","requestStage":"Request"}]}),
                Some(&session),
            )
            .await?;
            cdp.command(
                "Network.setBlockedURLs",
                json!({"urls":filter::blocked_urls(true)}),
                Some(&session),
            )
            .await?;
            if needs_action
                && let Some(first) = action::excite(cdp, &session, target.goal.as_deref()).await?
            {
                if let Some(discovery) = &mut capture.discovery {
                    discovery.select(&first);
                }
                let previous = capture.completed.len();
                let navigations = capture.document_requests;
                // Non-navigating passes share this deadline. An admitted
                // document gets its own finite cap inside observe.
                capture.awaiting_search = first.search_input && first.destination.is_none();
                let deadline = tokio::time::Instant::now()
                    + if capture.awaiting_search {
                        DEBOUNCED_SEARCH_CAP
                    } else {
                        Duration::from_millis(750)
                    };
                capture
                    .observe(cdp, &session, &target.url, events, Some(deadline))
                    .await?;
                let mut searched = first.search_input && first.destination.is_none();
                if first.revealed
                    && !first.search_input
                    && first.destination.is_none()
                    && !capture.completed[previous..].iter().any(|(_, frame)| {
                        frame.response_headers.contains_key("x-reify-form-controls")
                            || crate::discovery::search_response(&frame.url)
                    })
                    && !capture
                        .pending
                        .values()
                        .any(|(_, frame)| crate::discovery::search_response(&frame.url))
                    && capture.document_requests == navigations
                    && tokio::time::Instant::now() < deadline
                    && let Some(second) = action::excite_after_reveal(
                        cdp,
                        &session,
                        target.goal.as_deref(),
                        &first.page,
                    )
                    .await?
                {
                    searched = second.search_input && second.destination.is_none();
                    if let Some(discovery) = &mut capture.discovery {
                        discovery.select(&second);
                    }
                    capture.awaiting_search = searched;
                    let deadline = if searched {
                        tokio::time::Instant::now() + DEBOUNCED_SEARCH_CAP
                    } else {
                        deadline
                    };
                    capture
                        .observe(cdp, &session, &target.url, events, Some(deadline))
                        .await?;
                }
                if searched
                    && capture.document_requests == navigations
                    && let Some(facet) =
                        action::excite_facets(cdp, &session, target.goal.as_deref(), &first.page)
                            .await?
                {
                    if let Some(discovery) = &mut capture.discovery {
                        discovery.select(&facet);
                    }
                    capture.awaiting_search = false;
                    capture
                        .observe(
                            cdp,
                            &session,
                            &target.url,
                            events,
                            Some(tokio::time::Instant::now() + Duration::from_millis(750)),
                        )
                        .await?;
                }
            }
            for endpoint in capture.graphql_endpoints() {
                let query = introspection_query();
                let body = json!({"query":query});
                if !capture
                    .discovery
                    .as_ref()
                    .is_some_and(|discovery| discovery.allows(&endpoint, "POST", None, Some(&body)))
                {
                    continue;
                }
                let expression = format!(
                    "void fetch({},{{method:'POST',headers:{{'Content-Type':'application/json'}},body:JSON.stringify({}),credentials:'same-origin',redirect:'error'}}).catch(()=>{{}})",
                    json!(endpoint),
                    body
                );
                cdp.command(
                    "Runtime.evaluate",
                    json!({"expression":expression}),
                    Some(&session),
                )
                .await?;
                capture
                    .observe(
                        cdp,
                        &session,
                        &target.url,
                        events,
                        Some(tokio::time::Instant::now() + Duration::from_millis(750)),
                    )
                    .await?;
            }
        }
        let has_api = capture.completed.iter().any(|(_, frame)| {
            !frame.is_ssr_projection()
                && (200..300).contains(&frame.status_code)
                && (filter::is_html_form(frame)
                    || frame.response_body.is_some()
                        && filter::is_api(
                            frame,
                            frame
                                .response_headers
                                .get("content-type")
                                .map_or("", String::as_str),
                        ))
        });
        let expression = if has_api && !document_goal {
            "(()=>({url:location.href,title:document.title,links:Array.from(document.querySelectorAll('a[href]')).slice(0,512).map(a=>a.href)}))()"
        } else {
            RENDERED_DOM_SNAPSHOT
        };
        let page = cdp
            .command(
                "Runtime.evaluate",
                json!({"expression": expression, "returnByValue":true}),
                Some(&session),
            )
            .await?;
        if page.get("exceptionDetails").is_some() {
            return Err(failure("page inspection", "script evaluation failed"));
        }
        let value = &page["result"]["value"];
        let final_url = value["url"]
            .as_str()
            .and_then(|u| Url::parse(u).ok())
            .ok_or_else(|| failure("page inspection", "missing final URL"))?;
        let document_links = crate::crawl::landing_candidates(
            &final_url,
            value["links"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|value| value.as_str().and_then(|url| Url::parse(url).ok())),
        );
        let page_title = value["title"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let rendered_document = bounded_rendered_document(&final_url, value["html"].as_str());
        let mut cookie_urls = vec![target.url.as_str().to_owned()];
        cookie_urls.extend(capture.completed.iter().filter_map(|(_, frame)| {
            let mut url = frame.url.clone();
            let scheme = match url.scheme() {
                "ws" => "http",
                "wss" => "https",
                _ => return Some(url.to_string()),
            };
            url.set_scheme(scheme).ok()?;
            Some(url.to_string())
        }));
        let mut cookies = cdp
            .command(
                "Network.getCookies",
                json!({"urls":cookie_urls}),
                Some(&session),
            )
            .await?;
        let cookies = browser_cookies(&mut cookies)?;
        capture.auth.cookies(&target.url, cookies);
        capture.completed.sort_by_key(|(sequence, _)| *sequence);
        Ok(ProbeOutput {
            document_links,
            documents: Vec::new(),
            frames: capture.completed.into_iter().map(|(_, f)| f).collect(),
            auth: capture.auth.finish(),
            final_url,
            page_title,
            rendered_document,
            duration_ms: 0,
        })
    }
}
fn classify_navigation_error(error: &str) -> &'static str {
    if error.contains("ERR_HTTP_RESPONSE_CODE_FAILURE")
        || error.contains("ERR_HTTP_INVALID_RESPONSE")
    {
        "upstream returned an HTTP error response"
    } else if error.contains("ERR_NAME_")
        || error.contains("ERR_DNS_")
        || error.contains("ERR_CONNECTION_")
        || error.contains("ERR_INTERNET_DISCONNECTED")
        || error.contains("ERR_ADDRESS_")
    {
        "DNS or network connection error"
    } else if error.contains("ERR_CERT_")
        || error.contains("ERR_SSL_")
        || error.contains("ERR_TLS_")
    {
        "TLS handshake or certificate error"
    } else if error.contains("TIMED_OUT") || error.contains("TIMEOUT") {
        "navigation timed out"
    } else {
        "Chromium reported a navigation error"
    }
}

fn introspection_query() -> String {
    let mut reference = "kind name".to_owned();
    for _ in 0..7 {
        reference = format!("kind name ofType {{ {reference} }}");
    }
    let input = format!("name description defaultValue type {{ {reference} }}");
    format!(
        "query ReifyIntrospection {{ __schema {{ queryType {{ name }} mutationType {{ name }} subscriptionType {{ name }} types {{ kind name description fields(includeDeprecated: true) {{ name description args {{ {input} }} type {{ {reference} }} }} inputFields {{ {input} }} enumValues(includeDeprecated: true) {{ name description }} interfaces {{ kind name }} possibleTypes {{ kind name }} }} }} }}"
    )
}
fn bounded_rendered_document(url: &Url, html: Option<&str>) -> Option<RenderedDocument> {
    let html = html.filter(|s| !s.trim().is_empty())?;
    let truncated = if html.len() > MAX_RENDERED_HTML {
        &html[..html.floor_char_boundary(MAX_RENDERED_HTML)]
    } else {
        html
    };
    (!truncated.trim().is_empty()).then(|| RenderedDocument {
        url: url.clone(),
        html: Arc::from(truncated),
    })
}
#[cfg(test)]
fn decode_body(response: &Value) -> Option<Value> {
    crate::protocol::decode_response(response, &HashMap::new()).ok()
}
struct Navigation {
    request_id: String,
    deadline: tokio::time::Instant,
    html_complete: bool,
    html_response: bool,
}
impl Navigation {
    fn new(request_id: &str) -> Self {
        Self {
            request_id: request_id.to_owned(),
            deadline: tokio::time::Instant::now() + NAVIGATION_CAP,
            html_complete: false,
            html_response: false,
        }
    }
}
#[derive(Default)]
struct Capture {
    websockets: crate::websocket::Capture,
    pending: HashMap<String, (u64, CapturedFrame)>,
    completed: Vec<(u64, CapturedFrame)>,
    auth: AuthExtractor,
    next: u64,
    discovery: Option<crate::discovery::Discovery>,
    api_policy: Option<crate::discovery::Discovery>,
    anonymous_client: Option<reqwest::Client>,
    document_requests: u64,
    awaiting_search: bool,
}
impl Capture {
    fn for_target(target: &Target) -> Result<Self, ReifyError> {
        if target.allowed_api_hosts.is_empty() {
            return Ok(Self::default());
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_millis(500))
            .build()
            .map_err(|error| failure("anonymous API client", error))?;
        Ok(Self {
            api_policy: Some(crate::discovery::Discovery::new_with_allowed_api_hosts(
                target.url.clone(),
                String::new(),
                target.allowed_api_hosts.clone(),
            )),
            anonymous_client: Some(client),
            ..Self::default()
        })
    }

    fn api_policy_for(&self, url: &Url) -> Option<&crate::discovery::Discovery> {
        self.discovery
            .as_ref()
            .filter(|policy| policy.allows_api_origin(url))
            .or_else(|| {
                self.api_policy
                    .as_ref()
                    .filter(|policy| policy.allows_api_origin(url))
            })
    }

    // Chromium can ignore Cookie overrides in Fetch.continueRequest. Fulfill
    // allowlisted API traffic through an HTTP client with no browser state.
    async fn anonymous_response(&self, url: &Url, request: &Value) -> Option<Value> {
        let policy = self.api_policy_for(url)?;
        let method = request["method"].as_str()?;
        if method == "OPTIONS" {
            if !policy.allows(url, "GET", None, None) {
                return None;
            }
            let header = |name: &str| {
                request["headers"]
                    .as_object()?
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(name))?
                    .1
                    .as_str()
            };
            if !matches!(header("access-control-request-method")?, "GET" | "POST") {
                return None;
            }
            let headers = header("access-control-request-headers").unwrap_or("");
            if headers.len() > 2048
                || !headers.is_empty()
                    && headers.split(',').any(|name| {
                        reqwest::header::HeaderName::from_bytes(name.trim().as_bytes()).is_err()
                    })
            {
                return None;
            }
            return Some(json!({"responseCode":204,"responseHeaders":[
                {"name":"Access-Control-Allow-Origin","value":policy.page.origin().ascii_serialization()},
                {"name":"Access-Control-Allow-Credentials","value":"true"},
                {"name":"Access-Control-Allow-Methods","value":"GET, POST"},
                {"name":"Access-Control-Allow-Headers","value":headers}
            ]}));
        }
        let client = self.anonymous_client.as_ref()?;
        let body = request
            .as_object()
            .and_then(crate::discovery::json_request_body);
        if !policy.allows(url, method, None, body.as_ref()) {
            return None;
        }
        let mut outgoing = match method {
            "GET" => client.get(url.clone()),
            "POST" => client.post(url.clone()).json(body.as_ref()?),
            _ => return None,
        };
        outgoing = outgoing
            .header("origin", policy.page.origin().ascii_serialization())
            .header("accept-encoding", "identity");
        let mut response = outgoing.send().await.ok()?;
        if response.status().is_redirection()
            || response
                .content_length()
                .is_some_and(|length| length > MAX_BODY as u64)
        {
            return None;
        }
        let status = response.status().as_u16();
        let headers: Vec<_> = response
            .headers()
            .iter()
            .filter_map(|(name, value)| {
                matches!(
                    name.as_str(),
                    "content-type"
                        | "access-control-allow-origin"
                        | "access-control-allow-credentials"
                        | "access-control-expose-headers"
                        | "vary"
                )
                .then(|| {
                    value
                        .to_str()
                        .ok()
                        .map(|value| json!({"name":name.as_str(),"value":value}))
                })
                .flatten()
            })
            .collect();
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if bytes.len().saturating_add(chunk.len()) > MAX_BODY {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        Some(json!({"responseCode":status,"responseHeaders":headers,
            "body":base64::engine::general_purpose::STANDARD.encode(bytes)}))
    }

    fn graphql_endpoints(&self) -> Vec<Url> {
        let mut endpoints = Vec::new();
        for (_, frame) in &self.completed {
            if frame.is_ssr_projection()
                || !frame
                    .url
                    .path_segments()
                    .is_some_and(|mut parts| parts.any(|part| part.eq_ignore_ascii_case("graphql")))
            {
                continue;
            }
            let mut endpoint = frame.url.clone();
            endpoint.set_query(None);
            endpoint.set_fragment(None);
            if !endpoints.contains(&endpoint)
                && !self.completed.iter().any(|(_, other)| {
                    other.url.origin() == endpoint.origin()
                        && other.url.path() == endpoint.path()
                        && other.response_body.as_ref().is_some_and(|body| {
                            body.pointer("/data/__schema").is_some_and(Value::is_object)
                        })
                })
            {
                endpoints.push(endpoint);
                if endpoints.len() == 4 {
                    break;
                }
            }
        }
        endpoints
    }
    fn has_pending_requests(&self) -> bool {
        self.pending.values().any(|(_, frame)| {
            !frame
                .response_headers
                .get("x-reify-stream")
                .is_some_and(|kind| kind == "sse")
        })
    }
    fn matches_goal(&self, goal: &str) -> bool {
        fn stem(word: &str) -> String {
            let word = word.to_lowercase();
            if word.len() > 4
                && let Some(root) = word.strip_suffix("ies")
            {
                return format!("{root}y");
            }
            if word.len() > 3 && !word.ends_with("ss") {
                return word.strip_suffix('s').unwrap_or(&word).to_owned();
            }
            word
        }
        fn fields_match(value: &Value, keywords: &[String], depth: usize) -> bool {
            if depth >= 64 {
                return false;
            }
            match value {
                Value::Object(fields) => fields.iter().any(|(name, value)| {
                    let name = stem(name);
                    keywords.iter().any(|keyword| name.contains(keyword))
                        || fields_match(value, keywords, depth + 1)
                }),
                Value::Array(values) => values
                    .iter()
                    .any(|value| fields_match(value, keywords, depth + 1)),
                _ => false,
            }
        }
        let keywords: Vec<_> = goal
            .to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|word| {
                word.len() > 2 && !["the", "for", "and", "with", "please"].contains(word)
            })
            .map(stem)
            .collect();
        keywords.is_empty()
            || self.completed.iter().any(|(_, frame)| {
                let endpoint: Vec<_> = frame
                    .url
                    .as_str()
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|word| !word.is_empty())
                    .map(stem)
                    .collect();
                keywords
                    .iter()
                    .any(|keyword| endpoint.iter().any(|word| word.contains(keyword)))
                    || [&frame.request_body, &frame.response_body]
                        .iter()
                        .any(|body| {
                            body.as_ref()
                                .is_some_and(|body| fields_match(body, &keywords, 0))
                        })
            })
    }
    async fn observe(
        &mut self,
        cdp: &CdpClient,
        session: &str,
        target: &Url,
        events: &mut tokio::sync::mpsc::Receiver<CdpEvent>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<(), ReifyError> {
        let mut bodies = FuturesUnordered::new();
        let mut readiness = FuturesUnordered::new();
        let mut document_ready = self.discovery.is_some();
        let mut native_form_ready = false;
        let mut successful_html_response = false;
        let mut initial_html_complete = false;
        let mut initialization_deadline = None;
        let mut navigation: Option<Navigation> = None;
        let mut scripts = std::collections::HashSet::new();
        let mut stylesheets = std::collections::HashSet::new();
        let mut last_activity = tokio::time::Instant::now();
        loop {
            let quiet = last_activity
                + if self.awaiting_search {
                    DEBOUNCED_SEARCH_QUIET_WINDOW
                } else {
                    NETWORK_QUIET_WINDOW
                };
            // Redirects and event chatter cannot reset the first admitted
            // document's cap. The outer probe deadline still covers every await.
            let effective_deadline = initialization_deadline.or_else(|| {
                navigation
                    .as_ref()
                    .map(|nav| {
                        if self.discovery.is_none() {
                            deadline.map_or(nav.deadline, |deadline| deadline.min(nav.deadline))
                        } else {
                            nav.deadline
                        }
                    })
                    .or(deadline)
            });
            tokio::select! {
                biased;
                _ = async {
                    match effective_deadline {
                        Some(deadline) => tokio::time::sleep_until(deadline).await,
                        None => std::future::pending().await,
                    }
                } => {
                    // Completed HTML may still be waiting for dynamic imports
                    // to install search listeners. Extend this phase only once.
                    if self.discovery.is_none() && initialization_deadline.is_none()
                        && initial_html_complete && !native_form_ready
                        && (!scripts.is_empty() || !stylesheets.is_empty())
                        && let Some(deadline) = effective_deadline
                    {
                        initialization_deadline = Some(deadline + NAVIGATION_INITIALIZATION_GRACE);
                        continue;
                    }
                    if navigation.is_some() || !document_ready {
                        // Do not leave a paused navigation blocking the final
                        // Runtime inspection after the finite allowance expires.
                        cdp.command("Page.stopLoading", json!({}), Some(session)).await?;
                    }
                    break;
                },
                Some((sequence, frame, response)) = bodies.next(), if !bodies.is_empty() => {
                    let mut frame: CapturedFrame = frame;
                    if let Ok(response) = response { frame.response_body = crate::protocol::decode_response(&response, &frame.response_headers).ok(); }
                    // Bodies can be unavailable after eviction or for 204 responses;
                    // retain the completed request and response metadata in that case.
                    self.completed.push((sequence, frame));
                    last_activity = tokio::time::Instant::now();
                }
                Some(ready) = readiness.next(), if !readiness.is_empty() => {
                    let ready: Result<Value, ReifyError> = ready;
                    if ready.is_ok_and(|response| response["result"]["value"] == true) {
                        document_ready = true;
                        native_form_ready = true;
                        last_activity = tokio::time::Instant::now();
                    }
                }
                // Dynamic imports need not delay Page.load. Give their search
                // listeners time to initialize before the one discovery click.
                // A native form can still settle without unrelated resources.
                _ = tokio::time::sleep_until(quiet), if document_ready && !self.has_pending_requests() && bodies.is_empty()
                    && (self.discovery.is_some() || native_form_ready || scripts.is_empty() && stylesheets.is_empty()) => break,
                event = events.recv() => {
                    let mut event = event.ok_or_else(|| failure("CDP events", "socket closed or event queue overflowed"))?;
                    if event.session_id.as_deref() != Some(session) { continue; }
                    if event.method == "Fetch.requestPaused" {
                        let request = &event.params["request"];
                        let kind = event.params["resourceType"].as_str().unwrap_or("");
                        let body = request.as_object().and_then(crate::discovery::json_request_body);
                        let allowed = request["url"].as_str().and_then(|url| Url::parse(url).ok())
                            .filter(|url| {
                                let preflight = request["method"] == "OPTIONS" && self.api_policy_for(url).is_some();
                                !filter::nonessential_type(kind) && !filter::is_tracker(url)
                                    && (preflight || self.discovery.as_ref().is_none_or(|discovery| discovery.allows(url, request["method"].as_str().unwrap_or(""), event.params["networkId"].as_str(), body.as_ref())))
                                    && (preflight || self.api_policy_for(url).is_none_or(|policy| policy.allows(url, request["method"].as_str().unwrap_or(""), None, body.as_ref())))
                            });
                        let allowed_request = allowed.is_some();
                        let strip_credentials = allowed
                            .as_ref()
                            .is_some_and(|url| self.api_policy_for(url).is_some());
                        if allowed_request && deadline.is_some()
                            && event.params["resourceType"] == "Document"
                            && let Some(id) = event.params["networkId"].as_str()
                        {
                            let nav = navigation.get_or_insert_with(|| Navigation::new(id));
                            if nav.request_id != id || !nav.html_complete {
                                nav.request_id = id.to_owned();
                                nav.html_complete = false;
                                nav.html_response = false;
                                document_ready = false;
                            }
                        }
                        let mut params = json!({"requestId":event.params["requestId"]});
                        let method = if strip_credentials {
                            if let Some(response) = self.anonymous_response(allowed.as_ref().ok_or_else(metadata::invalid)?, request).await {
                                params.as_object_mut().ok_or_else(metadata::invalid)?.extend(response.as_object().ok_or_else(metadata::invalid)?.clone());
                                "Fetch.fulfillRequest"
                            } else {
                                params["errorReason"] = json!("BlockedByClient");
                                "Fetch.failRequest"
                            }
                        } else if let Some(url) = allowed {
                            if url.scheme() == "http" && self.discovery.as_ref().is_some_and(|discovery| discovery.page.scheme() == "https")
                            {
                                // Never forward credentials through an HTTP
                                // canonicalization hop, even on the same host.
                                params["headers"] = json!([]);
                            }
                            "Fetch.continueRequest"
                        } else {
                            params["errorReason"] = json!("BlockedByClient");
                            "Fetch.failRequest"
                        };
                        cdp.command(method, params, Some(session)).await?;
                        let settled_navigation = navigation.as_ref().is_some_and(|nav| nav.html_complete || document_ready)
                            || self.discovery.is_none() && document_ready;
                        if !settled_navigation || allowed_request && !filter::is_static_type(kind) {
                            if allowed_request && matches!(kind, "Fetch" | "XHR") { self.awaiting_search = false; }
                            last_activity = tokio::time::Instant::now();
                        }
                        continue;
                    }
                    let document_request = (event.method == "Network.requestWillBeSent" && event.params["type"] == "Document")
                        .then(|| event.params["requestId"].as_str().map(str::to_owned)).flatten();
                    if let Some(id) = event.params["requestId"].as_str() {
                        if event.method == "Network.requestWillBeSent" && event.params["type"] == "Script" && scripts.len() < MAX_FRAMES {
                            scripts.insert(id.to_owned());
                        } else if event.method == "Network.requestWillBeSent" && event.params["type"] == "Stylesheet" && stylesheets.len() < MAX_FRAMES {
                            stylesheets.insert(id.to_owned());
                        } else if matches!(event.method.as_str(), "Network.loadingFinished" | "Network.loadingFailed") {
                            let script_finished = scripts.remove(id);
                            let stylesheet_finished = stylesheets.remove(id);
                            if (script_finished || stylesheet_finished) && self.discovery.is_none() && !native_form_ready {
                                last_activity = tokio::time::Instant::now();
                            }
                        }
                    }
                    if document_request.is_some() { self.document_requests = self.document_requests.saturating_add(1); }
                    // Search HTML can stand alone. Other form navigations may
                    // still need their blocking scripts to expose API traffic.
                    let completed_html = event.method == "Network.loadingFinished"
                        && navigation.as_ref().is_some_and(|nav| {
                            event.params["requestId"].as_str() == Some(nav.request_id.as_str())
                                && self.pending.get(&nav.request_id).is_some_and(|(_, frame)| {
                                    filter::is_html_form(frame) && crate::discovery::search_response(&frame.url)
                                })
                        });
                    let completed_document = event.method == "Network.loadingFinished"
                        && navigation.as_ref().is_some_and(|nav| nav.html_response && event.params["requestId"].as_str() == Some(nav.request_id.as_str()));
                    if event.method == "Network.responseReceived" && let Some(nav) = &mut navigation
                        && event.params["requestId"].as_str() == Some(nav.request_id.as_str())
                    {
                        nav.html_response = event.params["response"]["mimeType"].as_str().is_some_and(|mime| matches!(mime, "text/html" | "application/xhtml+xml"));
                        successful_html_response = nav.html_response
                            && event.params["response"]["status"].as_u64().is_some_and(|status| (200..300).contains(&status));
                    }
                    if event.method == "Page.loadEventFired" { document_ready = true; last_activity = tokio::time::Instant::now(); }
                    let id = event.params["requestId"].as_str().map(str::to_owned);
                    let was_pending = id.as_ref().is_some_and(|id| self.pending.contains_key(id));
                    let api_request = event.method == "Network.requestWillBeSent" && matches!(event.params["type"].as_str(), Some("XHR" | "Fetch"));
                    if let Some((sequence, frame)) = self.event(&mut event, target)? {
                        if bodies.len() >= 16 { return Err(failure("capture", "response concurrency limit exceeded")); }
                        bodies.push(async move {
                            let response = cdp.command("Network.getResponseBody", json!({"requestId":sequence.1}), Some(session)).await;
                            (sequence.0, frame, response)
                        });
                    }
                    if let Some(id) = document_request
                        && self.pending.contains_key(&id)
                    {
                        document_ready = false;
                        if deadline.is_some() || self.discovery.is_none() {
                            let nav = navigation.get_or_insert_with(|| Navigation::new(&id));
                            nav.request_id = id;
                            nav.html_complete = false;
                            nav.html_response = false;
                            successful_html_response = false;
                            initial_html_complete = false;
                        }
                    }
                    if completed_html && scripts.is_empty() && let Some(nav) = &mut navigation {
                        nav.html_complete = true;
                        document_ready = true;
                    }
                    let retained = id.as_ref().is_some_and(|id| self.pending.contains_key(id));
                    if api_request && retained { self.awaiting_search = false; }
                    if was_pending || retained { last_activity = tokio::time::Instant::now(); }
                    if completed_document && self.discovery.is_none() && !document_ready && readiness.is_empty() {
                        // Await DOMContentLoaded in the page while continuing to
                        // service network interception on the CDP connection.
                        readiness.push(cdp.command("Runtime.evaluate", json!({"expression":DOM_READY_FORM, "returnByValue":true,"awaitPromise":true}), Some(session)));
                    }
                    if completed_document && self.discovery.is_none() {
                        initial_html_complete = successful_html_response;
                    }
                }
            }
        }
        Ok(())
    }
    fn event(
        &mut self,
        event: &mut CdpEvent,
        target: &Url,
    ) -> Result<Option<PendingBody>, ReifyError> {
        if event.method.starts_with("Network.webSocket") {
            self.websockets.event(
                event,
                (target, target),
                &mut self.auth,
                &mut self.completed,
                &mut self.next,
            )?;
            return Ok(None);
        }
        let p = &mut event.params;
        let Some(Value::String(id)) = p.get_mut("requestId").map(Value::take) else {
            return Ok(None);
        };
        if event.method == "Network.eventSourceMessageReceived" {
            let Some(data) = p.get("data").and_then(Value::as_str) else {
                return Ok(None);
            };
            if self.completed.len() >= MAX_FRAMES
                || self.next >= MAX_FRAMES as u64
                || data.len() > MAX_BODY
            {
                return Ok(None);
            }
            let Some((_, mut frame)) = self.pending.get(&id).cloned() else {
                return Ok(None);
            };
            let payload = serde_json::from_str::<Value>(data)
                .unwrap_or_else(|_| Value::String(data.to_owned()));
            frame.response_body = Some(payload);
            frame.id = Uuid::new_v4();
            frame.timestamp = Utc::now();
            frame
                .response_headers
                .insert("x-reify-stream".into(), "sse".into());
            frame
                .response_headers
                .insert("content-type".into(), "text/event-stream".into());
            self.completed.push((self.next, frame));
            self.next += 1;
            return Ok(None);
        }
        match event.method.as_str() {
            "Network.requestWillBeSent" => {
                // Redirects reuse request IDs; never associate an old body or auth
                // header with a new URL. The final hop becomes the captured exchange.
                self.pending.remove(&id);
                if self.next >= MAX_FRAMES as u64 {
                    return Ok(None);
                }
                if filter::is_static_type(p["type"].as_str().unwrap_or("")) {
                    return Ok(None);
                }
                let resource_type = match p["type"].as_str() {
                    Some("XHR") => ResourceType::Xhr,
                    Some("Fetch") => ResourceType::Fetch,
                    _ => ResourceType::Other,
                };
                let redirected = p.get("redirectResponse").is_some();
                let r = p
                    .get_mut("request")
                    .and_then(Value::as_object_mut)
                    .ok_or_else(metadata::invalid)?;
                let url = Url::parse(
                    r.get("url")
                        .and_then(Value::as_str)
                        .ok_or_else(metadata::invalid)?,
                )
                .map_err(|_| metadata::invalid())?;
                let method = match r.get_mut("method").map(Value::take) {
                    Some(Value::String(method)) => method,
                    _ => return Err(metadata::invalid()),
                };
                let discovery_body = crate::discovery::json_request_body(r);
                if let Some(discovery) = &mut self.discovery {
                    // Invalidate provenance before scoping, including redirects
                    // that leave the origin and subsequently return to it.
                    discovery.request(&id, &url, &method, redirected);
                    if !discovery.allows(&url, &method, Some(&id), discovery_body.as_ref()) {
                        return Ok(None);
                    }
                }
                let api_policy = self.api_policy_for(&url);
                let allowlisted_cross_origin = api_policy.is_some();
                if api_policy.is_some_and(|policy| {
                    !policy.allows(&url, &method, None, discovery_body.as_ref())
                }) {
                    return Ok(None);
                }
                if !(filter::is_first_party(target, &url)
                    || self
                        .discovery
                        .as_ref()
                        .is_some_and(|discovery| discovery.page.origin() == url.origin()))
                    && !allowlisted_cross_origin
                    || filter::is_noise(&url, "")
                {
                    return Ok(None);
                }
                let mut request_headers =
                    metadata::headers(r.get_mut("headers").ok_or_else(metadata::invalid)?)?;
                if allowlisted_cross_origin {
                    request_headers.retain(|name, _| {
                        ["accept", "content-type", "origin"]
                            .iter()
                            .any(|safe| name.eq_ignore_ascii_case(safe))
                    });
                }
                let had_body = r.get("postData").is_some()
                    || r.get("postDataEntries").is_some()
                    || r.get("hasPostData").and_then(Value::as_bool) == Some(true);
                let read_only_search_post = self.api_policy_for(&url).is_some_and(|discovery| {
                    discovery.is_read_only_search_post(&url, &method, discovery_body.as_ref())
                });
                let request_body = if read_only_search_post {
                    // The anonymous request uses JSON even when the browser
                    // client labels its JSON body as form-urlencoded.
                    request_headers.insert("content-type".into(), "application/json".into());
                    discovery_body
                } else if reify_core::domain::BodyEncoding::from_headers(&request_headers)
                    == Some(reify_core::domain::BodyEncoding::Graphql)
                    && !r.contains_key("postDataEntries")
                {
                    match r.get_mut("postData").map(Value::take) {
                        Some(Value::String(post)) if post.len() <= MAX_BODY => {
                            let mut body = serde_json::Map::new();
                            body.insert("query".into(), Value::String(post));
                            Some(Value::Object(body))
                        }
                        _ => None,
                    }
                } else {
                    crate::protocol::decode_request_fields(r, &request_headers)
                        .ok()
                        .flatten()
                };
                if !allowlisted_cross_origin {
                    self.auth.observe_headers(&request_headers, true);
                }
                if reify_core::domain::is_mutating_method(&method)
                    && had_body
                    && request_body.is_none()
                {
                    return Ok(None);
                }
                let frame = CapturedFrame {
                    id: Uuid::new_v4(),
                    url,
                    method,
                    request_headers,
                    request_body,
                    status_code: 0,
                    response_headers: if read_only_search_post {
                        HashMap::from([("x-reify-read-only-search-post".into(), "true".into())])
                    } else {
                        HashMap::new()
                    },
                    response_body: None,
                    timestamp: Utc::now(),
                    resource_type,
                };
                let sequence = self.next;
                self.next += 1;
                self.pending.insert(id, (sequence, frame));
            }
            "Network.responseReceived" => {
                // Own the correlation while validating. An invalid replacement
                // cannot leave earlier successful metadata available for replay.
                let Some((sequence, mut frame)) = self.pending.remove(&id) else {
                    return Ok(None);
                };
                let response = p
                    .get_mut("response")
                    .and_then(Value::as_object_mut)
                    .ok_or_else(metadata::invalid)?;
                let status =
                    metadata::status(response.get("status").ok_or_else(metadata::invalid)?)?;
                let mut response_headers =
                    metadata::headers(response.get_mut("headers").ok_or_else(metadata::invalid)?)?;
                let read_only_search_post = frame
                    .response_headers
                    .contains_key("x-reify-read-only-search-post");
                // These keys describe trusted capture provenance, not upstream
                // HTTP metadata. Recreate them only from the observed protocol.
                response_headers.retain(|name, _| !name.starts_with("x-reify-"));
                if read_only_search_post {
                    response_headers.insert("x-reify-read-only-search-post".into(), "true".into());
                }
                frame.status_code = status;
                frame.response_headers = response_headers;
                if (200..300).contains(&status)
                    && frame.method == "GET"
                    && let Some(form) = self
                        .discovery
                        .as_ref()
                        .and_then(|discovery| discovery.controls(&id, &frame.url))
                    && let Ok(controls) = serde_json::to_string(&form.controls)
                    && controls.len() <= 16 * 1024
                {
                    frame
                        .response_headers
                        .insert("x-reify-form-controls".into(), controls);
                }
                let mime = response
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !mime.is_empty()
                    && !frame
                        .response_headers
                        .keys()
                        .any(|name| name.eq_ignore_ascii_case("content-type"))
                {
                    frame
                        .response_headers
                        .insert("content-type".into(), mime.into());
                }
                if mime.eq_ignore_ascii_case("text/event-stream")
                    || frame
                        .response_headers
                        .get("content-type")
                        .is_some_and(|mime| {
                            mime.split(';').next().is_some_and(|mime| {
                                mime.trim().eq_ignore_ascii_case("text/event-stream")
                            })
                        })
                {
                    frame
                        .response_headers
                        .insert("x-reify-stream".into(), "sse".into());
                }
                if self.api_policy_for(&frame.url).is_none() {
                    self.auth.observe_headers(&frame.response_headers, false);
                }
                if filter::is_api(&frame, mime) {
                    self.pending.insert(id, (sequence, frame));
                }
            }
            "Network.loadingFailed" => {
                self.pending.remove(&id);
                if let Some(discovery) = &mut self.discovery {
                    discovery.finish(&id);
                }
            }
            "Network.loadingFinished" => {
                if let Some(discovery) = &mut self.discovery {
                    discovery.finish(&id);
                }
                let Some((sequence, frame)) = self.pending.remove(&id) else {
                    return Ok(None);
                };
                if frame.status_code == 0 {
                    return Ok(None);
                }
                if filter::is_html_form(&frame) {
                    self.completed.push((sequence, frame));
                    return Ok(None);
                }
                if p["encodedDataLength"]
                    .as_u64()
                    .is_some_and(|n| n > MAX_BODY as u64)
                {
                    self.completed.push((sequence, frame));
                    return Ok(None);
                }
                return Ok(Some(((sequence, id), frame)));
            }
            _ => {}
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chromium_override_is_retained_by_clones_and_tenant_scoping() {
        use reify_core::tenant::{TenantContext, TenantId};
        let tenant = TenantContext::new(TenantId::new("renderer-config").unwrap());
        use crate::process::ChromiumSandbox;
        for (engine, expected, sandbox) in [
            (ProbeEngine::new(), None, ChromiumSandbox::Enabled),
            (
                ProbeEngine::with_chromium("/missing/explicit-chromium"),
                Some(Path::new("/missing/explicit-chromium")),
                ChromiumSandbox::Enabled,
            ),
            (
                ProbeEngine::with_chromium_options(ChromiumLaunchOptions {
                    executable: Some(PathBuf::from("/missing/explicit-chromium")),
                    sandbox: ChromiumSandbox::Disabled,
                }),
                Some(Path::new("/missing/explicit-chromium")),
                ChromiumSandbox::Disabled,
            ),
        ] {
            let cloned = engine.clone();
            let configured = engine
                .with_deep(true)
                .with_pool(NonZeroUsize::MIN, Duration::from_secs(1));
            let scoped = configured.for_tenant(tenant.clone());
            for probe in [&cloned, &configured, &scoped] {
                assert_eq!(probe.chromium_override(), expected);
                assert_eq!(probe.chromium_options().executable.as_deref(), expected);
                assert_eq!(probe.chromium_options().sandbox, sandbox);
            }
        }
    }

    fn event(method: &str, params: Value) -> CdpEvent {
        CdpEvent {
            method: method.into(),
            params,
            session_id: Some("page".into()),
        }
    }
    #[test]
    fn capture_joins_events_and_drops_redirected_or_failed_requests() {
        let target = Url::parse("https://example.com").unwrap();
        let mut capture = Capture::default();
        let request = |url: &str| {
            event(
                "Network.requestWillBeSent",
                json!({"requestId":"1","type":"Fetch","request":{"url":url,"method":"POST","headers":{"Authorization":"Bearer test"},"postData":"{\"query\":\"{x}\"}"}}),
            )
        };
        capture
            .event(&mut request("https://example.com/graphql"), &target)
            .unwrap();
        assert_eq!(capture.pending.len(), 1);
        capture.event(&mut event("Network.responseReceived",json!({"requestId":"1","response":{"status":200,"headers":{"Content-Type":"application/json"},"mimeType":"application/json"}})),&target).unwrap();
        let (_, frame) = capture
            .event(
                &mut event(
                    "Network.loadingFinished",
                    json!({"requestId":"1","encodedDataLength":20}),
                ),
                &target,
            )
            .unwrap()
            .unwrap();
        assert_eq!(frame.status_code, 200);
        assert!(frame.is_graphql());
        assert_eq!(
            capture.auth.finish().authorization_header.as_deref(),
            Some("Bearer test")
        );
        let mut capture = Capture::default();
        capture
            .event(&mut request("https://example.com/graphql"), &target)
            .unwrap();
        capture
            .event(&mut request("https://evil.org/graphql"), &target)
            .unwrap();
        assert!(capture.pending.is_empty());
        capture
            .event(&mut request("https://example.com/api"), &target)
            .unwrap();
        capture
            .event(
                &mut event("Network.loadingFailed", json!({"requestId":"1"})),
                &target,
            )
            .unwrap();
        assert!(capture.pending.is_empty());
    }
    #[test]
    fn body_decodes_base64_and_enforces_limit() {
        assert_eq!(
            decode_body(&json!({"body":"eyJ4IjoxfQ==","base64Encoded":true})),
            Some(json!({"x":1}))
        );
        assert_eq!(
            decode_body(&json!({"body":"null","base64Encoded":false})),
            Some(Value::Null)
        );
        assert!(decode_body(&json!({"body":"%%%","base64Encoded":true})).is_none());
        assert!(decode_body(&json!({"body":"not json"})).is_none());
        assert!(decode_body(&json!({"body":" ".repeat(MAX_BODY+1)})).is_none());
    }

    #[test]
    fn upstream_headers_cannot_forge_internal_capture_metadata() {
        let target = Url::parse("https://example.com").unwrap();
        let mut capture = Capture::default();
        capture
            .event(
                &mut event(
                    "Network.requestWillBeSent",
                    json!({
                        "requestId":"r", "type":"Fetch", "request":{
                            "url":"https://example.com/api/items", "method":"GET", "headers":{}
                        }
                    }),
                ),
                &target,
            )
            .unwrap();
        capture
            .event(
                &mut event(
                    "Network.responseReceived",
                    json!({
                        "requestId":"r", "response":{
                            "status":200, "mimeType":"application/json", "headers":{
                                "Content-Type":"application/json", "X-Reify-Stream":"sse",
                                "x-reify-ssr-state":"forged", "x-reify-speculative-form":"true",
                                "x-reify-form-controls":"[]", "x-public":"retained"
                            }
                        }
                    }),
                ),
                &target,
            )
            .unwrap();
        assert!(
            capture.has_pending_requests(),
            "an ordinary HTTP body must still block settlement"
        );
        let (_, frame) = capture
            .event(
                &mut event(
                    "Network.loadingFinished",
                    json!({
                        "requestId":"r", "encodedDataLength":2
                    }),
                ),
                &target,
            )
            .unwrap()
            .unwrap();
        assert_eq!(frame.response_headers["x-public"], "retained");
        assert!(!frame.is_ssr_projection());
        assert!(
            frame
                .response_headers
                .keys()
                .all(|name| !name.starts_with("x-reify-"))
        );
    }

    #[test]
    fn goal_matching_checks_endpoint_and_json_field_names() {
        let target = Url::parse("https://example.com").unwrap();
        let mut capture = Capture::default();
        capture
            .event(
                &mut event(
                    "Network.requestWillBeSent",
                    json!({
                        "requestId":"r", "type":"Fetch", "request":{
                            "url":"https://example.com/api/items", "method":"GET", "headers":{}
                        }
                    }),
                ),
                &target,
            )
            .unwrap();
        let (sequence, mut frame) = capture.pending.remove("r").unwrap();
        frame.response_body = Some(json!({"data":[{"stories":[], "title":"catalog"}]}));
        capture.completed.push((sequence, frame));
        assert!(capture.matches_goal("items"));
        assert!(capture.matches_goal("stories"));
        assert!(capture.matches_goal("ITEM"));
        assert!(capture.matches_goal("story"));
        assert!(capture.matches_goal("Stories"));
        assert!(!capture.matches_goal("catalog"));
        capture.completed[0].1.url = Url::parse("https://example.com/api/stories").unwrap();
        capture.completed[0].1.response_body = Some(json!([]));
        assert!(capture.matches_goal("story"));
        assert!(capture.matches_goal("stories"));
    }

    #[test]
    fn navigation_errors_report_only_a_safe_category() {
        for (error, category) in [
            (
                "net::ERR_HTTP_RESPONSE_CODE_FAILURE",
                "upstream returned an HTTP error response",
            ),
            (
                "net::ERR_NAME_NOT_RESOLVED",
                "DNS or network connection error",
            ),
            (
                "net::ERR_CONNECTION_REFUSED",
                "DNS or network connection error",
            ),
            (
                "net::ERR_SSL_PROTOCOL_ERROR",
                "TLS handshake or certificate error",
            ),
            (
                "net::ERR_CERT_AUTHORITY_INVALID",
                "TLS handshake or certificate error",
            ),
            ("net::ERR_TIMED_OUT", "navigation timed out"),
            (
                "secret upstream text",
                "Chromium reported a navigation error",
            ),
        ] {
            assert_eq!(classify_navigation_error(error), category);
        }
    }

    #[test]
    fn discovery_does_not_widen_capture_to_a_declared_cross_origin_form() {
        let target = Url::parse("https://example.com").unwrap();
        let mut capture = Capture::default();
        let request = |url: &str| {
            event(
                "Network.requestWillBeSent",
                json!({
                    "requestId":"r", "type":"Fetch", "request":{
                        "url":url, "method":"GET", "headers":{}
                    }
                }),
            )
        };
        capture
            .event(
                &mut request("https://search.example.org/api/search"),
                &target,
            )
            .unwrap();
        assert!(capture.pending.is_empty());
        capture.discovery = Some(crate::discovery::Discovery::new(
            target.clone(),
            "papers".into(),
        ));
        capture
            .event(
                &mut request("https://search.example.org/api/search"),
                &target,
            )
            .unwrap();
        assert!(capture.pending.is_empty());
        capture
            .event(
                &mut request("https://search.example.org.evil.com/api/search"),
                &target,
            )
            .unwrap();
        assert!(capture.pending.is_empty());
    }

    #[test]
    fn successful_get_form_html_is_completed_without_reading_its_body() {
        let target = Url::parse("https://example.com").unwrap();
        let mut discovery = crate::discovery::Discovery::new(target.clone(), "books".into());
        discovery.select(&action::ActionResult {
            page: target.clone(),
            revealed: false,
            search_input: true,
            destination: Some(Url::parse("https://example.com/search").unwrap()),
            form: Some(action::FormConstraints {
                destination: Url::parse("https://example.com/search").unwrap(),
                method: "GET".into(),
                controls: vec![action::FormControl {
                    name: "q".into(),
                    kind: "string".into(),
                    required: true,
                    min_length: Some(2),
                    max_length: Some(80),
                    values: None,
                }],
            }),
        });
        let mut capture = Capture {
            discovery: Some(discovery),
            ..Capture::default()
        };
        capture
            .event(
                &mut event(
                    "Network.requestWillBeSent",
                    json!({
                        "requestId":"search",
                        "type":"Document",
                        "request":{
                            "url":"https://example.com/search?q=books",
                            "method":"GET",
                            "headers":{}
                        }
                    }),
                ),
                &target,
            )
            .unwrap();
        capture
            .event(
                &mut event(
                    "Network.responseReceived",
                    json!({
                        "requestId":"search",
                        "response":{
                            "status":200,
                            "headers":{},
                            "mimeType":"text/html"
                        }
                    }),
                ),
                &target,
            )
            .unwrap();
        assert!(capture.pending.contains_key("search"));
        assert!(
            capture.pending["search"]
                .1
                .response_headers
                .contains_key("x-reify-form-controls")
        );

        let completed = capture
            .event(
                &mut event(
                    "Network.loadingFinished",
                    json!({"requestId":"search","encodedDataLength":2_000_000}),
                ),
                &target,
            )
            .unwrap();

        assert!(completed.is_none());
        assert!(capture.pending.is_empty());
        assert_eq!(capture.completed.len(), 1);
        let frame = &capture.completed[0].1;
        assert_eq!(frame.url.as_str(), "https://example.com/search?q=books");
        assert_eq!(frame.method, "GET");
        assert_eq!(frame.status_code, 200);
        assert_eq!(frame.response_body, None);
        assert!(frame.response_headers.contains_key("x-reify-form-controls"));
    }
}

#[cfg(test)]
mod ownership_tests {
    use super::*;
    #[test]
    fn intercepted_headers_methods_and_raw_graphql_move_into_the_frame() {
        let target = Url::parse("https://example.com").unwrap();
        let mut event = CdpEvent {
            method: "Network.requestWillBeSent".into(),
            session_id: None,
            params: json!({"requestId":"r","type":"Fetch","request":{"url":"https://example.com/graphql","method":"POST","headers":{"Authorization":"Bearer fixture","Content-Type":"application/graphql"},"postData":"query { users { id } }"}}),
        };
        let auth = event.params["request"]["headers"]["Authorization"]
            .as_str()
            .unwrap()
            .as_ptr();
        let body = event.params["request"]["postData"]
            .as_str()
            .unwrap()
            .as_ptr();
        let method = event.params["request"]["method"].as_str().unwrap().as_ptr();
        let mut capture = Capture::default();
        capture.event(&mut event, &target).unwrap();
        let frame = &capture.pending["r"].1;
        assert_eq!(frame.request_headers["authorization"], "Bearer fixture");
        assert!(frame.is_graphql());
        assert_eq!(frame.request_headers["authorization"].as_ptr(), auth);
        assert_eq!(frame.method.as_ptr(), method);
        assert_eq!(
            frame.request_body.as_ref().unwrap()["query"]
                .as_str()
                .unwrap()
                .as_ptr(),
            body
        );
    }
}

#[cfg(test)]
mod ssr_tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_cdp_recovery_accounts_for_each_acquisition_in_this_call() {
        use crate::process::ChromiumSandbox;
        use std::os::unix::fs::{DirBuilderExt, symlink};
        // The fake browser stays alive but announces a closed endpoint, forcing
        // the existing CDP recovery path without changing production behavior.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let target = Target::new("http://127.0.0.1/probe", Some("search".into())).unwrap();
        for sandbox in [ChromiumSandbox::Enabled, ChromiumSandbox::Disabled] {
            let directory =
                std::env::temp_dir().join(format!("reify-diagnostics-{}", Uuid::new_v4()));
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&directory)
                .unwrap();
            let binary = directory.join("chromium");
            symlink(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/process/policy-shell"),
                &binary,
            )
            .unwrap();
            std::fs::write(directory.join("mode"), "ready").unwrap();
            std::fs::write(directory.join("port"), port.to_string()).unwrap();
            let direct = ProbeEngine::with_chromium_options(ChromiumLaunchOptions {
                executable: Some(binary.clone()),
                sandbox,
            });
            let mut direct_diagnostics = ProbeDiagnostics::default();
            let direct_result = tokio::time::timeout(
                Duration::from_secs(6),
                direct.run(&target, &mut direct_diagnostics),
            )
            .await
            .unwrap();
            assert!(direct_result.is_err());
            assert_eq!(direct_diagnostics.browser_launches, 1);
            assert_eq!(direct_diagnostics.browser_reuses, 0);
            drop(direct);
            for seed_pool in [false, true] {
                let engine = ProbeEngine::with_chromium_options(ChromiumLaunchOptions {
                    executable: Some(binary.clone()),
                    sandbox,
                })
                .with_pool(NonZeroUsize::new(100).unwrap(), Duration::from_secs(60));
                if seed_pool {
                    drop(engine.pool.as_ref().unwrap().acquire().await.unwrap());
                }
                let mut diagnostics = ProbeDiagnostics::default();
                let result = tokio::time::timeout(
                    Duration::from_secs(6),
                    engine.run(&target, &mut diagnostics),
                )
                .await
                .unwrap();
                assert!(result.is_err());
                assert_eq!(diagnostics.browser_launches, if seed_pool { 1 } else { 2 });
                assert_eq!(diagnostics.browser_reuses, u32::from(seed_pool));
                drop(engine);
            }
            tokio::task::spawn_blocking(|| {
                crate::process::wait_for_cleanup(Duration::from_secs(3))
            })
            .await
            .unwrap()
            .unwrap();
            let launches: Vec<_> = std::fs::read_dir(&directory)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| {
                    path.extension()
                        .is_some_and(|extension| extension == "argv")
                })
                .collect();
            assert_eq!(launches.len(), 5);
            for launch in launches {
                let contents = std::fs::read_to_string(launch).unwrap();
                let argv: Vec<_> = contents.lines().collect();
                assert_eq!(Path::new(argv[0]), binary);
                assert_eq!(
                    argv.iter()
                        .filter(|argument| **argument == "--no-sandbox")
                        .count(),
                    usize::from(sandbox == ChromiumSandbox::Disabled)
                );
            }
            std::fs::remove_dir_all(directory).unwrap();
        }
    }

    #[tokio::test]
    async fn ssr_hit_returns_state_without_ever_starting_chromium() {
        let engine = ProbeEngine::with_chromium("/missing/reify-test-chromium");
        let target = Target::new("https://example.com/items", Some("search items".into())).unwrap();
        let frame = CapturedFrame {
            id: Uuid::new_v4(),
            url: target.url.clone(),
            method: "GET".into(),
            request_headers: HashMap::new(),
            request_body: None,
            status_code: 200,
            response_headers: HashMap::from([("content-type".into(), "application/json".into())]),
            response_body: Some(json!({"items":[1]})),
            timestamp: Utc::now(),
            resource_type: ResourceType::Other,
        };
        let ready = std::future::ready(Some(ProbeOutput {
            document_links: Vec::new(),
            documents: Vec::new(),
            frames: vec![frame],
            auth: AuthContext::default(),
            final_url: target.url.clone(),
            page_title: Some("Items".into()),
            rendered_document: None,
            duration_ms: u64::MAX,
        }));
        let (output, diagnostics) = engine
            .probe_with_ssr(&target, Duration::from_secs(1), ready)
            .await
            .unwrap();
        assert_eq!(output.frames[0].response_body, Some(json!({"items":[1]})));
        assert_eq!(output.final_url, target.url);
        assert_eq!(output.page_title.as_deref(), Some("Items"));
        assert!(output.duration_ms < u64::MAX);
        assert_eq!(diagnostics, ProbeDiagnostics::default());
    }
    #[tokio::test]
    async fn ssr_misses_and_timeouts_fall_back_and_cancel_the_http_future() {
        struct Cancelled(Arc<AtomicBool>);
        impl Drop for Cancelled {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let engine = ProbeEngine::with_chromium("/missing/reify-test-chromium");
        let target = Target::new("https://example.com", None).unwrap();
        let miss = engine
            .probe_with_ssr(&target, Duration::from_secs(1), std::future::ready(None))
            .await
            .err()
            .unwrap();
        assert!(miss.to_string().contains("spawn Chromium"));
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancellation = cancelled.clone();
        let slow = async move {
            let _guard = Cancelled(cancellation);
            std::future::pending::<Option<ProbeOutput>>().await
        };
        let timeout = engine
            .probe_with_ssr(&target, Duration::from_millis(100), slow)
            .await
            .err()
            .unwrap();
        assert!(timeout.to_string().contains("spawn Chromium"));
        assert!(cancelled.load(Ordering::SeqCst));
    }
    #[tokio::test]
    async fn zero_deadline_does_not_poll_the_http_path() {
        let engine = ProbeEngine::new();
        let target = Target::new("https://example.com", None).unwrap();
        let result = engine
            .probe_with_ssr(&target, Duration::ZERO, async {
                panic!("zero-budget HTTP future was polled")
            })
            .await;
        assert!(result.is_err());
    }
    #[test]
    fn grpc_web_cdp_entries_are_binary_and_other_initiators_are_retained() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let event = |method: &str, params| CdpEvent {
            method: method.into(),
            params,
            session_id: Some("page".into()),
        };
        let target = Url::parse("https://example.com").unwrap();
        let mut capture = Capture::default();
        let payload = [0, 0, 0, 0, 4, 18, 2, 255, 128];
        capture.event(&mut event("Network.requestWillBeSent",json!({"requestId":"rpc","type":"Other","request":{"url":"https://example.com/Service/Call","method":"POST","headers":{"Content-Type":"application/grpc-web"},"postDataEntries":[{"bytes":STANDARD.encode(payload)}]}})),&target).unwrap();
        capture.event(&mut event("Network.responseReceived",json!({"requestId":"rpc","response":{"status":200,"headers":{"Content-Type":"application/grpc-web"},"mimeType":"application/grpc-web"}})),&target).unwrap();
        let (_, frame) = capture
            .event(
                &mut event(
                    "Network.loadingFinished",
                    json!({"requestId":"rpc","encodedDataLength":20}),
                ),
                &target,
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            frame.request_body,
            Some(json!({"fields":[{"number":2,"wireType":2,"value":"/4A="}]}))
        );
        assert_eq!(frame.resource_type, ResourceType::Other);
    }

    #[test]
    fn captures_typed_form_mutations_with_html_responses() {
        let event = |method: &str, params| CdpEvent {
            method: method.into(),
            params,
            session_id: Some("page".into()),
        };
        let target = Url::parse("https://example.com").unwrap();
        let mut capture = Capture::default();
        capture.event(&mut event("Network.requestWillBeSent", json!({"requestId":"form", "type":"Document", "request":{"url":"https://example.com/contact", "method":"POST", "headers":{"Content-Type":"application/x-www-form-urlencoded"}, "postData":"name=Ada&tag=rust&tag=systems"}})), &target).unwrap();
        capture.event(&mut event("Network.responseReceived",json!({"requestId":"form","response":{"status":200,"headers":{"Content-Type":"text/html"},"mimeType":"text/html"}})),&target).unwrap();
        let (_, frame) = capture
            .event(
                &mut event(
                    "Network.loadingFinished",
                    json!({"requestId":"form","encodedDataLength":10}),
                ),
                &target,
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            frame.request_body.unwrap(),
            json!({"name":"Ada","tag":["rust","systems"]})
        );
        assert_eq!(frame.method, "POST");
    }

    #[test]
    fn event_source_messages_become_bounded_json_stream_frames() {
        let event = |method: &str, params| CdpEvent {
            method: method.into(),
            params,
            session_id: Some("page".into()),
        };
        let target = Url::parse("https://example.com").unwrap();
        let mut capture = Capture::default();
        capture.event(
            &mut event(
                "Network.requestWillBeSent",
                json!({"requestId":"stream","type":"Other","request":{"url":"https://example.com/events","method":"GET","headers":{}}}),
            ),
            &target,
        ).unwrap();
        capture.event(
            &mut event(
                "Network.responseReceived",
                json!({"requestId":"stream","response":{"status":200,"headers":{"Content-Type":"text/event-stream"},"mimeType":"text/event-stream"}}),
            ),
            &target,
        ).unwrap();
        assert!(
            capture
                .event(
                    &mut event(
                        "Network.eventSourceMessageReceived",
                        json!({"requestId":"stream","data":"{\"id\":7}"}),
                    ),
                    &target,
                )
                .unwrap()
                .is_none()
        );
        capture
            .event(
                &mut event(
                    "Network.eventSourceMessageReceived",
                    json!({"requestId":"stream","data":"plain message"}),
                ),
                &target,
            )
            .unwrap();
        assert_eq!(capture.pending.len(), 1);
        assert_eq!(capture.completed.len(), 2);
        let frame = &capture.completed[0].1;
        assert_eq!(frame.response_body, Some(json!({"id":7})));
        assert_eq!(frame.response_headers["x-reify-stream"], "sse");
        assert_eq!(
            capture.completed[1].1.response_body,
            Some(json!("plain message"))
        );
    }
    #[test]
    fn event_source_sampling_shares_admission_with_pending_http_but_does_not_block_quiet() {
        let event = |method: &str, params| CdpEvent {
            method: method.into(),
            params,
            session_id: Some("page".into()),
        };
        let target = Url::parse("https://example.com").unwrap();
        let mut capture = Capture::default();
        for id in ["sse", "http"] {
            capture.event(&mut event("Network.requestWillBeSent",json!({"requestId":id,"type":"Other","request":{"url":format!("https://example.com/{id}"),"method":"GET","headers":{}}})),&target).unwrap();
            let mime = if id == "sse" {
                "text/event-stream"
            } else {
                "application/json"
            };
            capture.event(&mut event("Network.responseReceived",json!({"requestId":id,"response":{"status":200,"headers":{"content-type":mime},"mimeType":mime}})),&target).unwrap();
        }
        assert!(capture.has_pending_requests());
        for _ in 0..MAX_FRAMES + 10 {
            capture
                .event(
                    &mut event(
                        "Network.eventSourceMessageReceived",
                        json!({"requestId":"sse","data":"{\"id\":1}"}),
                    ),
                    &target,
                )
                .unwrap();
        }
        assert_eq!(capture.next, MAX_FRAMES as u64);
        assert_eq!(capture.completed.len(), MAX_FRAMES - 2);
        let ((sequence, _), frame) = capture
            .event(
                &mut event("Network.loadingFinished", json!({"requestId":"http"})),
                &target,
            )
            .unwrap()
            .unwrap();
        capture.completed.push((sequence, frame));
        assert!(!capture.has_pending_requests());
        let ((sequence, _), frame) = capture
            .event(
                &mut event("Network.loadingFinished", json!({"requestId":"sse"})),
                &target,
            )
            .unwrap()
            .unwrap();
        capture.completed.push((sequence, frame));
        assert_eq!(capture.completed.len(), MAX_FRAMES);
        let mut ids: Vec<_> = capture
            .completed
            .iter()
            .map(|(_, frame)| frame.id)
            .collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), MAX_FRAMES);
    }
    #[test]
    fn incomplete_mutation_bodies_never_become_empty_replay_plans() {
        let target = Url::parse("https://example.com").unwrap();
        for request in [
            json!({"url":"https://example.com/contact", "method":"POST", "headers":{"content-type":"application/x-www-form-urlencoded"}, "postData":"name=%GG"}),
            json!({"url":"https://example.com/contact", "method":"PATCH", "headers":{"content-type":"application/json"}, "hasPostData":true}),
            json!({"url":"https://example.com/contact", "method":"PUT", "headers":{"content-type":"application/json"}, "postData":"{invalid"}),
        ] {
            let mut capture = Capture::default();
            let mut event = CdpEvent {
                method: "Network.requestWillBeSent".into(),
                params: json!({"requestId":"bad", "type":"Fetch", "request":request}),
                session_id: Some("page".into()),
            };
            capture.event(&mut event, &target).unwrap();
            assert!(capture.pending.is_empty());
        }
    }
}

#[cfg(test)]
mod settle_tests {
    use super::*;
    use futures_util::SinkExt;
    use tokio_tungstenite::{accept_async, tungstenite::Message};

    async fn observe_sequence(
        capture: Capture,
        script: Vec<(u64, &'static str, Value)>,
        cap: Duration,
    ) -> (Duration, Capture, Vec<String>) {
        observe_sequence_with_native_form(capture, script, cap, true).await
    }

    async fn observe_sequence_with_native_form(
        mut capture: Capture,
        script: Vec<(u64, &'static str, Value)>,
        cap: Duration,
        native_form: bool,
    ) -> (Duration, Capture, Vec<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let commands = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = commands.clone();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            while let Some(Ok(Message::Text(text))) = socket.next().await {
                let request: Value = serde_json::from_str(&text).unwrap();
                let method = request["method"].as_str().unwrap();
                recorded.lock().unwrap().push(method.to_owned());
                let result = match method {
                    "Runtime.evaluate" => json!({"result":{"value":native_form}}),
                    "Network.getResponseBody" => {
                        json!({"body":"{\"items\":[1]}","base64Encoded":false})
                    }
                    "Page.stopLoading" | "Fetch.continueRequest" | "Fetch.failRequest" => json!({}),
                    _ => panic!("unexpected command: {method}"),
                };
                socket
                    .send(Message::Text(
                        json!({"id":request["id"],"result":result}).to_string(),
                    ))
                    .await
                    .unwrap();
            }
        });
        let client = CdpClient::connect(&format!("ws://{address}"))
            .await
            .unwrap();
        let (sender, mut events) = tokio::sync::mpsc::channel(64);
        let started = tokio::time::Instant::now();
        let emitter = tokio::spawn(async move {
            for (millis, method, params) in script {
                tokio::time::sleep_until(started + Duration::from_millis(millis)).await;
                sender
                    .send(CdpEvent {
                        method: method.into(),
                        session_id: Some("page".into()),
                        params,
                    })
                    .await
                    .unwrap();
            }
            std::future::pending::<()>().await;
        });
        capture
            .observe(
                &client,
                "page",
                &"https://example.com/".parse().unwrap(),
                &mut events,
                Some(started + cap),
            )
            .await
            .unwrap();
        let elapsed = started.elapsed();
        emitter.abort();
        server.abort();
        let commands = commands.lock().unwrap().clone();
        (elapsed, capture, commands)
    }

    #[tokio::test]
    async fn cold_observation_stops_a_document_that_never_becomes_ready() {
        let script = vec![(
            0,
            "Network.requestWillBeSent",
            json!({"requestId":"document","type":"Document","request":{"url":"https://example.com/","method":"GET","headers":{}}}),
        )];
        let (elapsed, _, commands) =
            observe_sequence(Capture::default(), script, Duration::from_millis(400)).await;
        assert!(elapsed >= Duration::from_millis(400));
        assert!(elapsed < Duration::from_secs(3), "elapsed={elapsed:?}");
        assert_eq!(commands, ["Page.stopLoading"]);
    }

    #[tokio::test]
    async fn unfinished_initialization_stops_after_one_grace() {
        let mut script = vec![
            (
                0,
                "Network.requestWillBeSent",
                json!({"requestId":"document","type":"Document","request":{"url":"https://example.com/","method":"GET","headers":{}}}),
            ),
            (
                5,
                "Network.responseReceived",
                json!({"requestId":"document","response":{"status":200,"mimeType":"text/html","headers":{}}}),
            ),
            (
                10,
                "Network.requestWillBeSent",
                json!({"requestId":"module","type":"Script","request":{"url":"https://example.com/module.js","method":"GET","headers":{}}}),
            ),
            (
                15,
                "Network.loadingFinished",
                json!({"requestId":"document"}),
            ),
            (20, "Page.loadEventFired", json!({})),
        ];
        for millis in (500..6000).step_by(500) {
            script.push((millis, "Network.requestWillBeSent", json!({"requestId":format!("module-{millis}"),"type":"Script","request":{"url":"https://example.com/more.js","method":"GET","headers":{}}})));
        }
        let cap = Duration::from_millis(100);
        let (elapsed, _, commands) =
            observe_sequence_with_native_form(Capture::default(), script, cap, false).await;
        assert!(elapsed >= cap + NAVIGATION_INITIALIZATION_GRACE);
        assert!(elapsed < cap + NAVIGATION_INITIALIZATION_GRACE + Duration::from_secs(3));
        assert_eq!(commands, ["Runtime.evaluate", "Page.stopLoading"]);
    }

    #[tokio::test]
    async fn cold_html_and_dom_ready_form_settle_despite_tracking_and_foreign_chatter() {
        let mut script = vec![
            (
                0,
                "Network.requestWillBeSent",
                json!({"requestId":"document","type":"Document","request":{"url":"https://example.com/","method":"GET","headers":{}}}),
            ),
            (
                5,
                "Network.responseReceived",
                json!({"requestId":"document","response":{"status":200,"mimeType":"text/html","headers":{}}}),
            ),
            (
                10,
                "Network.loadingFinished",
                json!({"requestId":"document"}),
            ),
        ];
        for millis in (20..1000).step_by(20) {
            for url in [
                "https://example.com/telemetry/collect",
                "https://evil.test/api/poll",
            ] {
                script.push((millis, "Network.requestWillBeSent", json!({"requestId":"noise","type":"XHR","request":{"url":url,"method":"GET","headers":{}}})));
            }
        }
        let (elapsed, capture, commands) =
            observe_sequence(Capture::default(), script, NAVIGATION_CAP).await;
        assert!(elapsed < Duration::from_secs(3), "elapsed={elapsed:?}");
        assert!(capture.completed.is_empty());
        assert_eq!(commands, ["Runtime.evaluate"]);
    }

    #[tokio::test]
    async fn debounced_frameless_search_waits_for_its_first_api_then_uses_normal_quiet() {
        let capture = Capture {
            discovery: Some(crate::discovery::Discovery::new(
                "https://example.com/".parse().unwrap(),
                "books".into(),
            )),
            awaiting_search: true,
            ..Capture::default()
        };
        let script = vec![
            (
                300,
                "Network.requestWillBeSent",
                json!({"requestId":"search","type":"Fetch","request":{"url":"https://example.com/api/search?q=books","method":"GET","headers":{}}}),
            ),
            (
                310,
                "Network.responseReceived",
                json!({"requestId":"search","response":{"status":200,"mimeType":"application/json","headers":{}}}),
            ),
            (
                320,
                "Network.loadingFinished",
                json!({"requestId":"search"}),
            ),
        ];
        let (elapsed, capture, _) = observe_sequence(capture, script, DEBOUNCED_SEARCH_CAP).await;
        assert!(elapsed >= Duration::from_millis(500), "elapsed={elapsed:?}");
        assert!(elapsed < Duration::from_secs(3), "elapsed={elapsed:?}");
        assert_eq!(capture.completed.len(), 1);
        assert!(!capture.awaiting_search);
    }

    async fn observe_with_delayed_request(delay: Option<Duration>) -> Option<(Duration, Capture)> {
        let listener = match tokio::net::TcpListener::bind("127.0.0.1:0").await {
            Ok(listener) => listener,
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => return None,
            Err(error) => panic!("could not bind mock CDP socket: {error}"),
        };
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            socket
                .send(Message::Text(
                    json!({
                        "method":"Page.loadEventFired",
                        "sessionId":"page",
                        "params":{}
                    })
                    .to_string(),
                ))
                .await
                .unwrap();
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
                for (method, params) in [
                    (
                        "Network.requestWillBeSent",
                        json!({
                            "requestId":"delayed",
                            "type":"Fetch",
                            "request":{
                                "url":"https://example.com/api/items",
                                "method":"GET",
                                "headers":{}
                            }
                        }),
                    ),
                    (
                        "Network.responseReceived",
                        json!({
                            "requestId":"delayed",
                            "response":{
                                "status":200,
                                "headers":{"content-type":"application/json"},
                                "mimeType":"application/json"
                            }
                        }),
                    ),
                    (
                        "Network.loadingFinished",
                        json!({"requestId":"delayed","encodedDataLength":18}),
                    ),
                ] {
                    socket
                        .send(Message::Text(
                            json!({"method":method,"sessionId":"page","params":params}).to_string(),
                        ))
                        .await
                        .unwrap();
                }
            }
            while let Some(Ok(Message::Text(text))) = socket.next().await {
                let request: Value = serde_json::from_str(&text).unwrap();
                if request["method"] == "Network.getResponseBody" {
                    socket
                        .send(Message::Text(
                            json!({
                                "id":request["id"],
                                "result":{"body":"{\"items\":[{\"id\":1}]}","base64Encoded":false}
                            })
                            .to_string(),
                        ))
                        .await
                        .unwrap();
                }
            }
        });
        let mut client = CdpClient::connect(&format!("ws://{address}"))
            .await
            .unwrap();
        let mut events = client.take_events().unwrap();
        let mut capture = Capture::default();
        let target = Url::parse("https://example.com/").unwrap();
        let started = Instant::now();
        tokio::time::timeout(
            Duration::from_secs(3),
            capture.observe(&client, "page", &target, &mut events, None),
        )
        .await
        .unwrap()
        .unwrap();
        let elapsed = started.elapsed();
        drop(client);
        server.abort();
        Some((elapsed, capture))
    }

    #[tokio::test]
    async fn page_load_settles_before_the_old_fixed_quiet_window() {
        let Some((elapsed, capture)) = observe_with_delayed_request(None).await else {
            return;
        };
        assert!(elapsed < Duration::from_secs(3), "settled in {elapsed:?}");
        assert!(capture.completed.is_empty());
    }

    #[tokio::test]
    async fn delayed_api_request_inside_the_quiet_window_is_captured() {
        let Some((elapsed, capture)) =
            observe_with_delayed_request(Some(Duration::from_millis(100))).await
        else {
            return;
        };
        assert!(elapsed < Duration::from_secs(3), "settled in {elapsed:?}");
        assert_eq!(capture.completed.len(), 1);
        assert_eq!(
            capture.completed[0].1.response_body,
            Some(json!({"items":[{"id":1}]}))
        );
    }

    #[test]
    fn bounded_rendered_document_trims_empty_and_truncates_utf8_boundaries() {
        let url = Url::parse("https://example.com/app").unwrap();
        assert!(bounded_rendered_document(&url, None).is_none());
        assert!(bounded_rendered_document(&url, Some("   \n\t ")).is_none());

        let mut oversized = "a".repeat(MAX_RENDERED_HTML - 1);
        oversized.push('é'); // 2 UTF-8 bytes straddling MAX_RENDERED_HTML
        oversized.push_str("<p>tail</p>");
        let rendered = bounded_rendered_document(&url, Some(&oversized)).unwrap();
        assert_eq!(rendered.url, url);
        assert!(rendered.html.len() <= MAX_RENDERED_HTML);
        assert_eq!(rendered.html.len(), MAX_RENDERED_HTML - 1);
    }
}
