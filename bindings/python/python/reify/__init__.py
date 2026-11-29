"""Native compilation and pooled HTTP, with optional Python and asyncio helpers."""
import asyncio
import json as _json
from collections.abc import Mapping
from types import TracebackType

from . import _native
from ._native import (
    HttpResponse, ReifyError, __version__, cache_key, compile_workflow_json,
    induce_schema_json, normalize_target_json, parse_document_markdown,
    render_request_json, synthesize_json,
)


def _encoded(value: object) -> str:
    """Accept the original JSON-string interface as well as Python values."""
    return value if isinstance(value, str) else _json.dumps(value, allow_nan=False)


def _headers_json(value: str | list | Mapping) -> str:
    return _encoded(list(value.items()) if isinstance(value, Mapping) else value)


def normalize_target(url: str, goal: str | None = None) -> dict:
    return _json.loads(normalize_target_json(url, goal))


def induce_schema(samples: list) -> dict:
    return _json.loads(induce_schema_json(_encoded(samples)))


def synthesize(url: str, frames: list, goal: str | None = None, auth: Mapping | None = None) -> dict:
    return _json.loads(synthesize_json(url, _encoded(frames), goal, None if auth is None else _encoded(auth)))


def compile_workflow(recipe: Mapping, tools: list) -> dict:
    return _json.loads(compile_workflow_json(_encoded(recipe), _encoded(tools)))


def render_request(tool: Mapping, arguments: Mapping) -> dict:
    return _json.loads(render_request_json(_encoded(tool), _encoded(arguments)))


def parse_document_links(html: str, url: str) -> list[dict]:
    return _json.loads(_native.parse_document_links(html, url))


def parse_document_contacts(html: str, url: str) -> dict:
    return _json.loads(_native.parse_document_contacts(html, url))


def lookup_profile(url: str, goal: str | None = None) -> dict | None:
    return _json.loads(_native.lookup_profile(url, goal))


def list_profiles() -> list[dict]:
    return _json.loads(_native.list_profiles())


async def synthesize_async(url: str, frames: list, goal: str | None = None, auth: Mapping | None = None) -> dict:
    return await asyncio.to_thread(synthesize, url, frames, goal, auth)


async def induce_schema_async(samples: list) -> dict:
    return await asyncio.to_thread(induce_schema, samples)


async def compile_workflow_async(recipe: Mapping, tools: list) -> dict:
    return await asyncio.to_thread(compile_workflow, recipe, tools)


async def render_request_async(tool: Mapping, arguments: Mapping) -> dict:
    return await asyncio.to_thread(render_request, tool, arguments)


class PreparedPlan:
    """Reuse a native input validator, with JSON-string and dict render methods."""
    __slots__ = ("_plan",)

    def __init__(self, tool_json: str | Mapping) -> None:
        self._plan = _native.PreparedPlan(_encoded(tool_json))

    def render_request_json(self, arguments_json: str) -> str:
        return self._plan.render_request_json(arguments_json)

    def render_request(self, arguments: Mapping) -> dict:
        return _json.loads(self.render_request_json(_encoded(arguments)))


class PreparedSession:
    """Reuse a native validator, response cache and HTTP pool across calls."""
    __slots__ = ("_session",)

    def __init__(self, tool_json: str | Mapping, *, timeout_ms: int = 20_000,
                 connect_timeout_ms: int = 5_000, max_response_bytes: int = 4_194_304) -> None:
        self._session = _native.PreparedSession(_encoded(tool_json), timeout_ms=timeout_ms,
            connect_timeout_ms=connect_timeout_ms, max_response_bytes=max_response_bytes)

    @property
    def closed(self) -> bool:
        return self._session.closed

    def close(self) -> None:
        self._session.close()

    def call(self, arguments_json: str | Mapping, headers_json: str | list | Mapping = "[]") -> HttpResponse:
        return self._session.call(_encoded(arguments_json), _headers_json(headers_json))

    async def call_async(self, arguments_json: str | Mapping, headers_json: str | list | Mapping = "[]") -> HttpResponse:
        return await asyncio.to_thread(self.call, arguments_json, headers_json)

    def __enter__(self) -> "PreparedSession":
        return self

    def __exit__(self, exc_type: type[BaseException] | None, exc_value: BaseException | None,
                 traceback: TracebackType | None) -> None:
        self.close()

    async def __aenter__(self) -> "PreparedSession":
        return self

    async def __aexit__(self, exc_type: type[BaseException] | None, exc_value: BaseException | None,
                        traceback: TracebackType | None) -> None:
        self.close()


class HttpClient:
    """Bounded native HTTP, with asyncio calls that run outside the event loop."""
    __slots__ = ("_client",)

    def __init__(self, *, timeout_ms: int = 20_000, connect_timeout_ms: int = 5_000,
                 max_response_bytes: int = 4_194_304) -> None:
        self._client = _native.HttpClient(timeout_ms=timeout_ms,
            connect_timeout_ms=connect_timeout_ms, max_response_bytes=max_response_bytes)

    @property
    def closed(self) -> bool:
        return self._client.closed

    def close(self) -> None:
        self._client.close()

    def request(self, method: str, url: str, headers_json: str | list | Mapping = "[]", body: bytes | None = None) -> HttpResponse:
        return self._client.request(method, url, _headers_json(headers_json), body)

    async def request_async(self, method: str, url: str, headers_json: str | list | Mapping = "[]", body: bytes | None = None) -> HttpResponse:
        return await asyncio.to_thread(self.request, method, url, headers_json, body)

    def __enter__(self) -> "HttpClient":
        return self

    def __exit__(self, exc_type: type[BaseException] | None, exc_value: BaseException | None,
                 traceback: TracebackType | None) -> None:
        self.close()

    async def __aenter__(self) -> "HttpClient":
        return self

    async def __aexit__(self, exc_type: type[BaseException] | None, exc_value: BaseException | None,
                        traceback: TracebackType | None) -> None:
        self.close()


__all__ = [
    "HttpClient", "HttpResponse", "PreparedPlan", "PreparedSession", "ReifyError", "__version__",
    "cache_key", "compile_workflow_json", "induce_schema_json", "normalize_target_json",
    "render_request_json", "synthesize_json", "normalize_target", "induce_schema", "synthesize",
    "compile_workflow", "render_request", "parse_document_markdown", "parse_document_links",
    "parse_document_contacts", "lookup_profile", "list_profiles", "synthesize_async",
    "induce_schema_async", "compile_workflow_async", "render_request_async",
]
