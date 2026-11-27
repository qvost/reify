//! Bounded, explicit workflow recipes and singular JSONPath data dependencies.
use super::{CompiledTool, ToolKind};
use crate::ReifyError;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use std::collections::BTreeSet;

pub(crate) fn invalid(message: impl Into<String>) -> ReifyError {
    ReifyError::SchemaValidationError(message.into())
}

/// A singular JSONPath: `$`, `.member`, `[index]`, and `["quoted member"]`.
/// Wildcards, filters, slices, recursion and negative indices are rejected.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct JsonPath {
    expression: String,
    segments: Vec<Segment>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Member(String),
    Index(usize),
}
impl Serialize for JsonPath {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.expression)
    }
}
impl TryFrom<String> for JsonPath {
    type Error = ReifyError;
    fn try_from(expression: String) -> Result<Self, Self::Error> {
        Self::parse(&expression)
    }
}
impl JsonPath {
    /// Parse at most 1,024 bytes and 64 selectors without evaluating user code.
    pub fn parse(expression: &str) -> Result<Self, ReifyError> {
        let bad = || invalid("expected a bounded singular JSONPath");
        if expression.len() > 1024 || !expression.starts_with('$') {
            return Err(bad());
        }
        let mut rest = &expression[1..];
        let mut segments = Vec::new();
        while !rest.is_empty() {
            if segments.len() == 64 {
                return Err(bad());
            }
            if let Some(member) = rest.strip_prefix('.') {
                let len = member
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                    .count();
                let name = member.get(..len).ok_or_else(bad)?;
                if name.is_empty() || name.as_bytes()[0].is_ascii_digit() {
                    return Err(bad());
                }
                segments.push(Segment::Member(name.into()));
                rest = &member[len..];
            } else if let Some(bracket) = rest.strip_prefix('[') {
                if bracket.starts_with('"') {
                    let mut strings =
                        serde_json::Deserializer::from_str(bracket).into_iter::<String>();
                    let name = strings.next().ok_or_else(bad)?.map_err(|_| bad())?;
                    rest = bracket.get(strings.byte_offset()..).ok_or_else(bad)?;
                    rest = rest.strip_prefix(']').ok_or_else(bad)?;
                    segments.push(Segment::Member(name));
                } else {
                    let end = bracket.find(']').ok_or_else(bad)?;
                    let digits = &bracket[..end];
                    if digits.is_empty()
                        || !digits.bytes().all(|b| b.is_ascii_digit())
                        || (digits.len() > 1 && digits.starts_with('0'))
                    {
                        return Err(bad());
                    }
                    let index = digits.parse().map_err(|_| bad())?;
                    segments.push(Segment::Index(index));
                    rest = &bracket[end + 1..];
                }
            } else {
                return Err(bad());
            }
        }
        Ok(Self {
            expression: expression.into(),
            segments,
        })
    }
    /// Select exactly one value, preserving null, arrays, objects and numeric types.
    pub fn select<'a>(&self, mut value: &'a Value) -> Result<&'a Value, ReifyError> {
        for segment in &self.segments {
            value = match segment {
                Segment::Member(key) => value.as_object().and_then(|object| object.get(key)),
                Segment::Index(index) => value.as_array().and_then(|array| array.get(*index)),
            }
            .ok_or_else(|| invalid("workflow JSONPath did not select a value"))?;
        }
        Ok(value)
    }
}

/// A dependency on invocation input or a successful earlier step's JSON response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkflowSource {
    /// Select from the workflow's original arguments.
    Input {
        /// Singular JSONPath into the arguments.
        path: JsonPath,
    },
    /// Select from an earlier successful JSON response.
    Step {
        /// Unique identifier of the producing step.
        step: String,
        /// Singular JSONPath into that response.
        path: JsonPath,
    },
}
/// Replace an existing JSON Pointer slot in one step's argument template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowBinding {
    /// RFC 6901 JSON Pointer to an existing slot; the root cannot be replaced.
    pub target: String,
    /// Value to copy, without string interpolation or coercion.
    pub source: WorkflowSource,
}
fn empty_arguments() -> Value {
    serde_json::json!({})
}
/// One recipe step refers only to a tool already present in the source mount.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowRecipeStep {
    /// Identifier for subsequent dependencies and failure reports.
    pub id: String,
    /// Exact source tool name.
    pub tool: String,
    /// Literal arguments, with explicit replaceable slots for bindings.
    #[serde(default = "empty_arguments")]
    pub arguments: Value,
    /// Typed bindings applied to the argument template.
    #[serde(default)]
    pub bindings: Vec<WorkflowBinding>,
}
/// Explicit authoring contract; synthesis never guesses causal relationships.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkflowRecipe {
    /// Public MCP tool name, distinct from the bootstrap tool.
    pub name: String,
    /// Task description supplied by the recipe's author.
    pub description: String,
    /// Object JSON Schema for the workflow's public invocation arguments.
    pub input_schema: Value,
    /// Between two and eight ordered calls.
    pub steps: Vec<WorkflowRecipeStep>,
    /// Select the successful workflow's final result.
    pub output: WorkflowSource,
}
/// A resolved step pins the complete source plan at compilation time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowStep {
    /// Stable step identifier.
    pub id: String,
    /// Immutable upstream plan; nested workflows and subscriptions are forbidden.
    pub tool: CompiledTool,
    /// Literal arguments, with replaceable binding slots.
    pub arguments: Value,
    /// Sources for dynamic arguments.
    pub bindings: Vec<WorkflowBinding>,
}
/// Sequential steps embedded in one compiled tool's execution plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowSpec {
    /// Ordered, fail-fast steps; no branches, loops or implicit retries.
    pub steps: Vec<WorkflowStep>,
    /// Typed final result selection.
    pub output: WorkflowSource,
}
impl WorkflowSpec {
    /// Maximum sequential calls per workflow.
    pub const MAX_STEPS: usize = 8;
    /// Maximum binding replacements per step.
    pub const MAX_BINDINGS: usize = 64;
    /// Maximum serialized recipe, including its input schema and literal arguments.
    pub const MAX_RECIPE_BYTES: usize = 256 * 1024;
    /// Maximum serialized resolved plan, including all pinned tool schemas.
    pub const MAX_PLAN_BYTES: usize = 4 * 1024 * 1024;
    /// Maximum serialized invocation or resolved step arguments.
    pub const MAX_ARGUMENT_BYTES: usize = 1024 * 1024;
    /// Maximum combined successful response bytes retained by an invocation.
    pub const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

    /// Validate ordered dependencies, replacement slots and executor restrictions.
    pub fn validate(&self) -> Result<(), ReifyError> {
        if !(2..=Self::MAX_STEPS).contains(&self.steps.len()) {
            return Err(invalid("workflow requires between two and eight steps"));
        }
        let mut seen = BTreeSet::new();
        for step in &self.steps {
            if !valid_name(&step.id) || seen.contains(step.id.as_str()) {
                return Err(invalid(
                    "workflow step IDs must be unique bounded identifiers",
                ));
            }
            if step.tool.execution_mode != ToolKind::WireRpc
                || step.tool.execution.pipeline.is_some()
                || step.tool.execution.websocket.is_some()
            {
                return Err(invalid("workflow steps must be ordinary HTTP JSON tools"));
            }
            if !step.arguments.is_object() || step.bindings.len() > Self::MAX_BINDINGS {
                return Err(invalid(
                    "workflow step arguments or binding count is invalid",
                ));
            }
            json_size(&step.arguments, Self::MAX_ARGUMENT_BYTES)?;
            let mut targets = Vec::new();
            for binding in &step.bindings {
                validate_source(&binding.source, &seen)?;
                let target = &binding.target;
                if target.is_empty()
                    || !target.starts_with('/')
                    || target.len() > 1024
                    || !valid_pointer(target)
                    || step.arguments.pointer(target).is_none()
                    || targets.iter().any(|other: &&str| {
                        other == &target.as_str()
                            || other
                                .strip_prefix(target.as_str())
                                .is_some_and(|s| s.starts_with('/'))
                            || target
                                .strip_prefix(*other)
                                .is_some_and(|s| s.starts_with('/'))
                    })
                {
                    return Err(invalid(
                        "workflow bindings require distinct nonoverlapping existing JSON Pointer slots",
                    ));
                }
                targets.push(target.as_str());
            }
            seen.insert(step.id.as_str());
        }
        validate_source(&self.output, &seen)?;
        json_size(self, Self::MAX_PLAN_BYTES)?;
        Ok(())
    }
    /// Authoritative mutation classification from the actual step methods.
    pub fn is_mutation(&self) -> bool {
        self.steps.iter().any(|step| {
            step.tool
                .execution_mode
                .is_mutating(&step.tool.execution.http_method)
        })
    }
}
/// Public workflow and step names use a compact, portable identifier alphabet.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !name.as_bytes()[0].is_ascii_digit()
}
fn valid_pointer(pointer: &str) -> bool {
    let mut bytes = pointer.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'~' && !matches!(bytes.next(), Some(b'0' | b'1')) {
            return false;
        }
    }
    true
}
fn validate_source(source: &WorkflowSource, seen: &BTreeSet<&str>) -> Result<(), ReifyError> {
    if let WorkflowSource::Step { step, .. } = source
        && !seen.contains(step.as_str())
    {
        return Err(invalid(
            "workflow dependencies must reference an earlier step",
        ));
    }
    Ok(())
}
/// Count serialized JSON bytes without allocating another copy of the value.
/// Fails while encoding as soon as the caller's limit would be exceeded.
pub fn json_size(value: &impl Serialize, limit: usize) -> Result<usize, ReifyError> {
    struct Counter {
        size: usize,
        limit: usize,
    }
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.limit.saturating_sub(self.size) {
                return Err(std::io::Error::other("workflow JSON byte limit exceeded"));
            }
            self.size += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter { size: 0, limit };
    serde_json::to_writer(&mut counter, value)
        .map_err(|_| invalid("workflow JSON byte limit exceeded or value is invalid"))?;
    Ok(counter.size)
}
