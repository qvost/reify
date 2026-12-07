use super::{CliError, failure};
use reify_probe::{
    cdp::CdpClient,
    process::{ChromiumLaunchOptions, ChromiumProcess},
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use tokio::task::JoinHandle;
use url::Url;

struct EventDrain(JoinHandle<()>);
impl Drop for EventDrain {
    fn drop(&mut self) {
        self.0.abort();
    }
}
pub(super) struct Browser {
    cdp: CdpClient,
    session: String,
    _events: EventDrain,
    _process: ChromiumProcess,
}
impl Browser {
    pub async fn open(options: &ChromiumLaunchOptions, url: &Url) -> Result<Self, CliError> {
        Self::open_with_ready(
            options,
            url,
            "window.reifyReady.then(() => window.readResult())",
        )
        .await
    }
    pub async fn open_app(options: &ChromiumLaunchOptions, url: &Url) -> Result<Self, CliError> {
        Self::open_with_ready(options, url, "window.appReady.then(() => true)").await
    }
    async fn open_with_ready(
        options: &ChromiumLaunchOptions,
        url: &Url,
        ready_expression: &str,
    ) -> Result<Self, CliError> {
        let process = ChromiumProcess::launch_with_options(options.clone()).await?;
        let mut cdp = CdpClient::connect(process.endpoint().as_str()).await?;
        let mut events = cdp
            .take_events()
            .ok_or_else(|| failure("benchmark CDP events unavailable"))?;
        let target = cdp
            .command("Target.createTarget", json!({"url":"about:blank"}), None)
            .await?;
        let target_id = target["targetId"]
            .as_str()
            .ok_or_else(|| failure("benchmark page missing targetId"))?;
        let attached = cdp
            .command(
                "Target.attachToTarget",
                json!({"targetId":target_id,"flatten":true}),
                None,
            )
            .await?;
        let session = attached["sessionId"]
            .as_str()
            .ok_or_else(|| failure("benchmark page missing sessionId"))?
            .to_owned();
        cdp.command("Page.enable", json!({}), Some(&session))
            .await?;
        cdp.command(
            "Page.setLifecycleEventsEnabled",
            json!({"enabled":true}),
            Some(&session),
        )
        .await?;
        let navigated = cdp
            .command("Page.navigate", json!({"url":url}), Some(&session))
            .await?;
        if navigated.get("errorText").is_some() {
            return Err(failure("benchmark browser navigation failed"));
        }
        let loader = navigated["loaderId"]
            .as_str()
            .ok_or_else(|| failure("benchmark navigation missing loaderId"))?;
        loop {
            let event = events
                .recv()
                .await
                .ok_or_else(|| failure("benchmark navigation event stream closed"))?;
            if event.session_id.as_deref() == Some(&session)
                && event.method == "Page.lifecycleEvent"
                && event.params["loaderId"] == loader
                && event.params["name"] == "load"
            {
                break;
            }
        }
        let browser = Self {
            cdp,
            session,
            _events: EventDrain(tokio::spawn(async move {
                while events.recv().await.is_some() {}
            })),
            _process: process,
        };
        browser.evaluate(ready_expression).await?;
        let actual = browser.evaluate("location.href").await?;
        if actual != url.as_str() {
            return Err(failure("benchmark browser navigated to an unexpected URL"));
        }
        Ok(browser)
    }
    pub async fn evaluate(&self, expression: &str) -> Result<Value, CliError> {
        let response = self
            .cdp
            .command(
                "Runtime.evaluate",
                json!({
                    "expression":expression,"awaitPromise":true,"returnByValue":true,
                }),
                Some(&self.session),
            )
            .await?;
        evaluation_value(response)
    }
    pub async fn result(&self) -> Result<Value, CliError> {
        self.evaluate("window.readResult()").await
    }
    pub async fn submit(&self, q: &str, category: &str) -> Result<Value, CliError> {
        self.evaluate(&format!(
            r#"(async () => {{
            const form = document.querySelector('#search');
            form.elements.namedItem('q').value = {};
            form.elements.namedItem('category').value = {};
            if (!form.checkValidity()) throw new Error('Invalid benchmark form');
            window.reifyPending = null;
            form.requestSubmit();
            if (!window.reifyPending) throw new Error('Form did not submit');
            await window.reifyPending;
            return window.readResult();
        }})()"#,
            json!(q),
            json!(category)
        ))
        .await
    }
    pub async fn context(&self) -> Result<String, CliError> {
        let context = self
            .evaluate(
                r#"(() => {
            const body = document.body.cloneNode(true);
            body.querySelectorAll('script,style,noscript').forEach(node => node.remove());
            return body.outerHTML;
        })()"#,
            )
            .await?;
        context
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| failure("benchmark browser returned no DOM context"))
    }
    pub async fn form_schema(&self) -> Result<Value, CliError> {
        let controls = self.evaluate(r#"Array.from(document.querySelector('#search').elements)
            .filter(control => control.name).map(control => ({
                name: control.name, tag: control.tagName, type: control.type,
                required: control.required,
                options: control.tagName === 'SELECT' ? Array.from(control.options, option => option.value) : []
            }))"#).await?;
        schema_from_controls(controls)
    }
    pub async fn version(&self) -> Result<String, CliError> {
        let result = self
            .cdp
            .command("Browser.getVersion", json!({}), None)
            .await?;
        result["product"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| failure("benchmark Chromium version unavailable"))
    }
}
fn evaluation_value(mut response: Value) -> Result<Value, CliError> {
    if response.get("exceptionDetails").is_some() {
        return Err(failure("benchmark browser JavaScript failed"));
    }
    response
        .get_mut("result")
        .and_then(|result| result.as_object_mut())
        .and_then(|result| result.remove("value"))
        .ok_or_else(|| failure("benchmark browser returned no value"))
}
#[derive(Deserialize)]
struct Control {
    name: String,
    tag: String,
    #[serde(rename = "type")]
    kind: String,
    required: bool,
    options: Vec<String>,
}
fn schema_from_controls(value: Value) -> Result<Value, CliError> {
    let controls: Vec<Control> = serde_json::from_value(value)?;
    let mut properties = Map::new();
    let mut required = BTreeSet::new();
    for control in controls {
        if control.name.is_empty() || properties.contains_key(&control.name) {
            return Err(failure(
                "benchmark form has empty or duplicate control names",
            ));
        }
        let mut schema = json!({"type":"string"});
        match control.tag.as_str() {
            "INPUT" if ["search", "text"].contains(&control.kind.as_str()) => {
                if control.required {
                    schema["minLength"] = json!(1);
                }
            }
            "SELECT" if control.kind == "select-one" && !control.options.is_empty() => {
                schema["enum"] = json!(control.options);
            }
            _ => {
                return Err(failure(
                    "benchmark DOM schema baseline encountered an unsupported control",
                ));
            }
        }
        if control.required {
            required.insert(control.name.clone());
        }
        properties.insert(control.name, schema);
    }
    if properties.is_empty() {
        return Err(failure("benchmark form has no named controls"));
    }
    Ok(
        json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exceptions_and_missing_values_are_never_successes() {
        assert!(evaluation_value(json!({"exceptionDetails":{},"result":{"value":true}})).is_err());
        assert!(evaluation_value(json!({"result":{"type":"undefined"}})).is_err());
        assert_eq!(
            evaluation_value(json!({"result":{"value":false}})).unwrap(),
            false
        );
        assert_eq!(
            evaluation_value(json!({"result":{"value":null}})).unwrap(),
            Value::Null
        );
    }
    fn controls() -> Value {
        json!([
            {"name":"q","tag":"INPUT","type":"search","required":true,"options":[]},
            {"name":"category","tag":"SELECT","type":"select-one","required":false,"options":["all","science","arts"]}
        ])
    }
    #[test]
    fn actual_control_mapping_classifies_independent_held_out_corpus() {
        let schema = schema_from_controls(controls()).unwrap();
        let validator = jsonschema::validator_for(&schema).unwrap();
        for case in super::super::fixture::labelled_inputs().unwrap() {
            assert_eq!(
                validator.is_valid(&case.arguments),
                case.accepted,
                "{}",
                case.name
            );
        }
    }
    #[test]
    fn unsupported_and_duplicate_controls_fail_closed() {
        assert!(schema_from_controls(json!([])).is_err());
        let mut duplicate = controls();
        duplicate[1]["name"] = json!("q");
        assert!(schema_from_controls(duplicate).is_err());
        let mut unsupported = controls();
        unsupported[0]["type"] = json!("number");
        assert!(schema_from_controls(unsupported).is_err());
        assert!(schema_from_controls(json!([{"name":"q"}])).is_err());
    }
}
