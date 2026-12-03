//! Thin PyO3 ABI. No Python references cross the detached Rust execution region.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::unreachable
)]
use pyo3::{exceptions::PyException, prelude::*, types::PyBytes};
use reify_bindings::{self as api, Transport, TransportOptions};
use reify_core::ReifyError as CoreError;
use std::sync::{
    OnceLock,
    atomic::{AtomicU32, Ordering},
};
use tokio::runtime::Runtime;

pyo3::create_exception!(reify, ReifyError, PyException);

static IMPORT_PID: AtomicU32 = AtomicU32::new(0);

fn check_process() -> Result<(), CoreError> {
    if IMPORT_PID.load(Ordering::Relaxed) != std::process::id() {
        return Err(CoreError::ExecutionError(
            "forked Python binding requires exec".into(),
        ));
    }
    Ok(())
}

fn detached<T: Send>(
    py: Python<'_>,
    operation: impl FnOnce() -> Result<T, CoreError> + Send,
) -> PyResult<T> {
    check_process().map_err(|error| python_error(py, error))?;
    py.detach(operation)
        .map_err(|error| python_error(py, error))
}

fn python_error(py: Python<'_>, error: CoreError) -> PyErr {
    let (code, message) = api::public_error(&error);
    let mapped = ReifyError::new_err(message);
    match mapped.value(py).setattr("code", code) {
        Ok(()) => mapped,
        Err(error) => error,
    }
}

// Process-lifetime runtime, shared by all Python clients and caller threads.
// Deliberately not torn down from Python GC, a foreign runtime, or finalization.
// A failed construction is remembered; no per-call runtime/thread retry storm.
fn runtime() -> Result<&'static Runtime, CoreError> {
    static RUNTIME: OnceLock<Result<Runtime, std::io::Error>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .max_blocking_threads(8)
                .thread_name("reify-python")
                .enable_all()
                .build()
        })
        .as_ref()
        .map_err(|_| CoreError::ExecutionError("cannot initialize Python binding runtime".into()))
}

#[pyfunction]
#[pyo3(signature = (url, goal=None))]
fn normalize_target_json(py: Python<'_>, url: &str, goal: Option<String>) -> PyResult<String> {
    detached(py, || api::normalize_target_json(url, goal))
}

#[pyfunction]
#[pyo3(signature = (url, goal=None))]
fn cache_key(py: Python<'_>, url: &str, goal: Option<String>) -> PyResult<String> {
    detached(py, || api::cache_key(url, goal))
}

#[pyfunction]
fn induce_schema_json(py: Python<'_>, samples_json: &str) -> PyResult<String> {
    detached(py, || api::induce_schema_json(samples_json))
}

#[pyfunction]
#[pyo3(signature = (url, frames_json="[]", goal=None, auth_json=None))]
fn synthesize_json(
    py: Python<'_>,
    url: &str,
    frames_json: &str,
    goal: Option<String>,
    auth_json: Option<&str>,
) -> PyResult<String> {
    detached(py, || {
        api::synthesize_json(url, frames_json, goal, auth_json)
    })
}

#[pyfunction]
fn compile_workflow_json(py: Python<'_>, recipe_json: &str, tools_json: &str) -> PyResult<String> {
    detached(py, || api::compile_workflow_json(recipe_json, tools_json))
}

#[pyfunction]
#[pyo3(signature = (workflow_json, arguments_json, credentials_json="{}", timeout_ms=20_000))]
fn execute_workflow_json(
    py: Python<'_>,
    workflow_json: &str,
    arguments_json: &str,
    credentials_json: &str,
    timeout_ms: u32,
) -> PyResult<String> {
    detached(py, || {
        if tokio::runtime::Handle::try_current().is_ok() {
            return Err(CoreError::ExecutionError(
                "cannot block a foreign Tokio runtime".into(),
            ));
        }
        runtime()?.block_on(api::execute_workflow_json(
            workflow_json,
            arguments_json,
            credentials_json,
            timeout_ms,
        ))
    })
}

#[pyfunction]
#[pyo3(signature = (url, goal=None, timeout_ms=5_000))]
fn probe_url_json(
    py: Python<'_>,
    url: &str,
    goal: Option<String>,
    timeout_ms: u32,
) -> PyResult<String> {
    detached(py, || {
        if tokio::runtime::Handle::try_current().is_ok() {
            return Err(CoreError::ExecutionError(
                "cannot block a foreign Tokio runtime".into(),
            ));
        }
        runtime()?.block_on(api::probe_url_json(url, goal, timeout_ms))
    })
}

#[pyfunction]
#[pyo3(signature = (url, goal=None, timeout_ms=5_000))]
fn probe_and_synthesize_json(
    py: Python<'_>,
    url: &str,
    goal: Option<String>,
    timeout_ms: u32,
) -> PyResult<String> {
    detached(py, || {
        if tokio::runtime::Handle::try_current().is_ok() {
            return Err(CoreError::ExecutionError(
                "cannot block a foreign Tokio runtime".into(),
            ));
        }
        runtime()?.block_on(api::probe_and_synthesize_json(url, goal, timeout_ms))
    })
}

#[pyfunction]
fn render_request_json(py: Python<'_>, tool_json: &str, arguments_json: &str) -> PyResult<String> {
    detached(py, || api::render_request_json(tool_json, arguments_json))
}

#[pyfunction]
#[pyo3(signature = (html, url, section=None))]
fn parse_document_markdown(
    py: Python<'_>,
    html: &str,
    url: &str,
    section: Option<&str>,
) -> PyResult<String> {
    detached(py, || api::parse_document_markdown(html, url, section))
}

#[pyfunction]
fn parse_document_links(py: Python<'_>, html: &str, url: &str) -> PyResult<String> {
    detached(py, || api::parse_document_links(html, url))
}

#[pyfunction]
fn parse_document_contacts(py: Python<'_>, html: &str, url: &str) -> PyResult<String> {
    detached(py, || api::parse_document_contacts(html, url))
}

#[pyfunction]
#[pyo3(signature = (url, goal=None))]
fn lookup_profile(py: Python<'_>, url: &str, goal: Option<String>) -> PyResult<String> {
    detached(py, || api::lookup_profile(url, goal))
}

#[pyfunction]
fn list_profiles(py: Python<'_>) -> PyResult<String> {
    detached(py, api::list_profiles)
}

/// Prepared ordinary HTTP tool; reuses schema validation across renders.
#[pyclass(frozen, module = "reify._native")]
struct PreparedPlan(api::PreparedPlan);

#[pymethods]
impl PreparedPlan {
    #[new]
    fn new(py: Python<'_>, tool_json: &str) -> PyResult<Self> {
        detached(py, || api::PreparedPlan::new(tool_json)).map(Self)
    }

    fn render_request_json(&self, py: Python<'_>, arguments_json: &str) -> PyResult<String> {
        detached(py, || self.0.render_request_json(arguments_json))
    }
}

/// Prepared HTTP tool with one reusable validator and pooled client.
#[pyclass(frozen, module = "reify._native")]
struct PreparedSession(api::PreparedSession);

#[pymethods]
impl PreparedSession {
    #[new]
    #[pyo3(signature = (tool_json, *, timeout_ms=20_000, connect_timeout_ms=5_000, max_response_bytes=4_194_304))]
    fn new(
        py: Python<'_>,
        tool_json: &str,
        timeout_ms: u32,
        connect_timeout_ms: u32,
        max_response_bytes: u32,
    ) -> PyResult<Self> {
        detached(py, || {
            api::PreparedSession::new(
                tool_json,
                api::TransportOptions {
                    timeout_ms,
                    connect_timeout_ms,
                    max_response_bytes,
                },
            )
        })
        .map(Self)
    }

    #[getter]
    fn closed(&self) -> bool {
        check_process().is_err() || self.0.is_closed()
    }

    fn close(&self, py: Python<'_>) -> PyResult<()> {
        check_process().map_err(|error| python_error(py, error))?;
        self.0.close().map_err(|error| python_error(py, error))
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __exit__(
        &self,
        py: Python<'_>,
        _exc_type: &Bound<'_, PyAny>,
        _exc_value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.close(py)
    }

    #[pyo3(signature = (arguments_json, headers_json="[]"))]
    fn call(
        &self,
        py: Python<'_>,
        arguments_json: &str,
        headers_json: &str,
    ) -> PyResult<HttpResponse> {
        check_process().map_err(|error| python_error(py, error))?;
        let response = detached(py, || {
            let pending = self.0.prepare_call(arguments_json, headers_json)?;
            if tokio::runtime::Handle::try_current().is_ok() {
                return Err(CoreError::ExecutionError(
                    "cannot block a foreign Tokio runtime".into(),
                ));
            }
            runtime()?.block_on(pending.execute())
        })?;
        Ok(python_response(py, response))
    }
}

/// Complete wire response, preserving duplicate headers and binary bodies.
#[pyclass(frozen, module = "reify._native")]
struct HttpResponse {
    #[pyo3(get)]
    status: u16,
    #[pyo3(get)]
    protocol: String,
    #[pyo3(get)]
    headers: Vec<(String, Py<PyBytes>)>,
    #[pyo3(get)]
    body: Py<PyBytes>,
}

#[pymethods]
impl HttpResponse {
    /// Decode a copy of the retained bytes; the raw body remains available.
    #[pyo3(signature = (encoding="utf-8", errors="strict"))]
    fn text(&self, py: Python<'_>, encoding: &str, errors: &str) -> PyResult<String> {
        self.body
            .bind(py)
            .call_method1("decode", (encoding, errors))?
            .extract()
    }

    /// Parse JSON using Python's integer-preserving standard decoder.
    fn json(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(py
            .import("json")?
            .call_method1("loads", (self.body.bind(py),))?
            .unbind())
    }
}

/// Isolated pool with shared bounded runtime; requests release the Python GIL.
#[pyclass(frozen, module = "reify._native")]
struct HttpClient(Transport);

#[pymethods]
impl HttpClient {
    #[new]
    #[pyo3(signature = (*, timeout_ms=20_000, connect_timeout_ms=5_000, max_response_bytes=4_194_304))]
    fn new(
        py: Python<'_>,
        timeout_ms: u32,
        connect_timeout_ms: u32,
        max_response_bytes: u32,
    ) -> PyResult<Self> {
        detached(py, || {
            Transport::new(TransportOptions {
                timeout_ms,
                connect_timeout_ms,
                max_response_bytes,
            })
        })
        .map(Self)
    }

    #[getter]
    fn closed(&self) -> bool {
        check_process().is_err() || self.0.is_closed()
    }

    fn close(&self, py: Python<'_>) -> PyResult<()> {
        check_process().map_err(|error| python_error(py, error))?;
        self.0.close().map_err(|error| python_error(py, error))
    }

    #[pyo3(signature = (method, url, headers_json="[]", body=None))]
    fn request(
        &self,
        py: Python<'_>,
        method: &str,
        url: &str,
        headers_json: &str,
        body: Option<&[u8]>,
    ) -> PyResult<HttpResponse> {
        let response = detached(py, || {
            let pending = self.0.prepare(method, url, headers_json, body)?;
            if tokio::runtime::Handle::try_current().is_ok() {
                return Err(CoreError::ExecutionError(
                    "cannot block a foreign Tokio runtime".into(),
                ));
            }
            runtime()?.block_on(pending.execute())
        })?;
        Ok(python_response(py, response))
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __exit__(
        &self,
        py: Python<'_>,
        _exc_type: &Bound<'_, PyAny>,
        _exc_value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.close(py)
    }
}

fn python_response(py: Python<'_>, response: api::HttpResponse) -> HttpResponse {
    HttpResponse {
        status: response.status,
        protocol: response.protocol,
        headers: response
            .headers
            .into_iter()
            .map(|(name, value)| (name, PyBytes::new(py, &value).unbind()))
            .collect(),
        body: PyBytes::new(py, &response.body).unbind(),
    }
}

#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let _ =
        IMPORT_PID.compare_exchange(0, std::process::id(), Ordering::Relaxed, Ordering::Relaxed);
    check_process().map_err(|error| python_error(m.py(), error))?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add("ReifyError", m.py().get_type::<ReifyError>())?;
    m.add_class::<HttpClient>()?;
    m.add_class::<HttpResponse>()?;
    m.add_class::<PreparedPlan>()?;
    m.add_class::<PreparedSession>()?;
    m.add_function(wrap_pyfunction!(normalize_target_json, m)?)?;
    m.add_function(wrap_pyfunction!(cache_key, m)?)?;
    m.add_function(wrap_pyfunction!(induce_schema_json, m)?)?;
    m.add_function(wrap_pyfunction!(synthesize_json, m)?)?;
    m.add_function(wrap_pyfunction!(compile_workflow_json, m)?)?;
    m.add_function(wrap_pyfunction!(execute_workflow_json, m)?)?;
    m.add_function(wrap_pyfunction!(probe_url_json, m)?)?;
    m.add_function(wrap_pyfunction!(probe_and_synthesize_json, m)?)?;
    m.add_function(wrap_pyfunction!(render_request_json, m)?)?;
    m.add_function(wrap_pyfunction!(parse_document_markdown, m)?)?;
    m.add_function(wrap_pyfunction!(parse_document_links, m)?)?;
    m.add_function(wrap_pyfunction!(parse_document_contacts, m)?)?;
    m.add_function(wrap_pyfunction!(lookup_profile, m)?)?;
    m.add_function(wrap_pyfunction!(list_profiles, m)?)?;
    Ok(())
}
