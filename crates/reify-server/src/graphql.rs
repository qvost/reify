//! GraphQL SSE adaptation to the same bounded JSON message path as WebSockets.
use crate::proxy::UpstreamChunks;
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use reify_core::domain::{CompiledTool, ToolKind, graphql_sse::Decoder};
use std::collections::VecDeque;

pub(crate) fn is_sse(tool: &CompiledTool) -> bool {
    tool.execution_mode == ToolKind::StreamSubscription
        && tool
            .definition
            .metadata
            .as_ref()
            .is_some_and(|meta| meta.tags.iter().any(|tag| tag == "graphql"))
}
pub(crate) fn decode(chunks: UpstreamChunks) -> UpstreamChunks {
    Box::pin(stream::unfold(
        Some((chunks, Decoder::default(), VecDeque::new())),
        |state| async move {
            let (mut chunks, mut decoder, mut pending) = state?;
            loop {
                if let Some(message) = pending.pop_front() {
                    let result = serde_json::to_vec(&message)
                        .map(Bytes::from)
                        .map_err(|_| "cannot serialize GraphQL SSE message");
                    return Some((result, Some((chunks, decoder, pending))));
                }
                if decoder.is_complete() {
                    return None;
                }
                match chunks.next().await {
                    Some(Ok(bytes)) => match decoder.push(&bytes) {
                        Ok(messages) => pending.extend(messages),
                        Err(_) => return Some((Err("invalid GraphQL SSE stream"), None)),
                    },
                    Some(Err(message)) => return Some((Err(message), None)),
                    None => {
                        return match decoder.finish() {
                            Ok(()) => None,
                            Err(_) => Some((Err("incomplete GraphQL SSE stream"), None)),
                        };
                    }
                }
            }
        },
    ))
}
