# Pre-warmed wire profiles

The embedded catalog contains 25 services and 40 read operations. Profiles are
curated request plans, with `prewarmed` provenance; they are not browser captures
or stored authenticated sessions. No network requests occur during selection or
mounting, and no credentials ship in the catalog.

```sh
reify profiles
reify https://news.ycombinator.com 'search stories'
reify --fresh https://news.ycombinator.com 'search stories'
reify serve --no-profile
```

Domain matching uses complete DNS labels, including aliases and subdomains.
An explicit `*.` alias excludes the bare domain. Non-HTTP(S) URLs, URL credentials,
and nonstandard ports do not match. A goal selects the tools with the most
matching keywords; an unrelated goal falls through to live discovery. Without a
goal, all tools for the service are mounted.

The normal order is the process cache, then a matching embedded profile, then
a verified installed community profile, then SSR/Chromium discovery. Embedded
plans retain precedence. `--fresh` and its `--no-profile` alias bypass profiles.
The MCP bootstrap tool also accepts `fresh: true` to replace a cached generation
with live discovery; `reify call --fresh --gateway …` sends that option remotely.
Drift recovery always uses live discovery rather than reinstalling a stale plan.
`reify probe` remains a live wire diagnostic regardless of profiles.

`reify pull <domain>` extends the catalog with signed JSON plans from an explicitly
configured registry and local scoped public-key policy. These match exact domains
and have independent expiry and revision checks. See
[COMMUNITY_PROFILES.md](../../../../COMMUNITY_PROFILES.md) for installation,
publisher tooling, trust and refresh policy.

Tools enter `CachedApp` with the usual five-minute TTL. On process startup,
`warm_profiles()` validates the catalog and prepares request validators and MCP
wire definitions once. Subsequent empty-cache mounts clone those immutable plans.
The reported profile match duration covers selection and app construction;
it excludes process/runtime startup, initialization, and binding the listening
socket. Measure the complete server mount separately with:

```sh
cargo run --release -p reify-server --example profile_mount
```

This benchmark reports initialization separately, then 1,000 independent
empty-cache mounts, with the browser executable deliberately nonexistent.
The server integration test also checks a complete in-process profile mount
against a 1 ms budget after initialization. Hardware and scheduling affect
elapsed time; no fixed duration is printed as a measured result.

## Local profile cache

The optional local profile cache stores validated, credential-free observed or
OpenAPI HTTP plans. Its version-1 format, 1 MiB entry limit, 64-tool limit, private
permissions and atomic replacement remain fixed. The default policy retains up
to 128 entries for five minutes, with configurable ceilings of 1,024 entries and
one day. Restoration retains the original expiry.

`LocalProfileCache` operations are synchronous and acquire the private file lock
without waiting. `load_checked`, `replace_checked` and `invalidate_checked`
distinguish confirmed outcomes from unavailable I/O, including directory scans
and failed cleanup. The compatible `load`, `replace` and `invalidate` wrappers
still treat failures as optional cache misses or skipped mutations. Async
consumers must offload filesystem and validation work. The server coordinates
that work in publication order and disables restoration for the store lifetime
after uncertainty. It makes no crash-safe revocation guarantee after a failed
erase in a different process.

## Endpoints and credentials

The API origin may differ from the requested website. Credentials are resolved
for the actual rendered API URL at execution time. Linear and Stripe require an
Authorization header; GitHub private data also needs API-authorized credentials.
A website login cookie does not become an API token or cross origin boundaries.
Wikipedia's embedded plans use English Wikipedia, including when selected via
another Wikipedia subdomain. Use `--fresh` for discovery on a different edition
or for an operation outside the catalog.

The catalog follows these upstream API references:

| Service | Matched domains (aliases) | Pre-warmed endpoints |
| --- | --- | --- |
| arXiv | `arxiv.org` (`export.arxiv.org`) | `GET /api/query` (`search_query`, `max_results`) |
| CoinGecko | `coingecko.com` (`api.coingecko.com`) | `GET /api/v3/simple/price` (`ids`, `vs_currencies`); `GET /api/v3/search` (`query`) |
| Crates.io | `crates.io` (`api.crates.io`) | `GET /api/v1/crates` (`q`, `per_page`); `GET /api/v1/crates/{name}` |
| DuckDuckGo Instant Answer | `duckduckgo.com` (`api.duckduckgo.com`) | `GET /?format=json` (`q`) |
| DummyJSON | `dummyjson.com` | `GET /products` (`limit`, `skip`); `GET /products/search` (`q`) |
| Frankfurter FX Rates | `frankfurter.app` (`api.frankfurter.app`) | `GET /latest` (`from`, `to`) |
| GitHub | `github.com` (`api.github.com`) | `GET /search/repositories`; `GET /repos/{owner}/{repo}`; `GET /repos/{owner}/{repo}/issues` |
| GitLab | `gitlab.com` | `GET /api/v4/projects` (`search`) |
| Gutendex | `gutendex.com` | `GET /books/` (`search`) |
| Hacker News | `news.ycombinator.com` (`hn.algolia.com`) | `GET /api/v1/search` (`q`, `tags`, `page`); `GET /v0/item/{id}.json` |
| JSONPlaceholder | `jsonplaceholder.typicode.com` | `GET /posts` (`userId`); `GET /posts/{id}` |
| Linear | `linear.app` (`api.linear.app`) | `POST /graphql` (issue search, team listing) |
| npm Registry | `npmjs.com` (`registry.npmjs.org`, `registry.npmjs.com`) | `GET /-/v1/search` (`text`, `size`); `GET /{package}`; `GET /{package}/{version}` |
| Open-Elevation | `open-elevation.com` (`api.open-elevation.com`) | `GET /api/v1/lookup` (`locations`) |
| Open Library | `openlibrary.org` | `GET /search.json` (`q`) |
| Open-Meteo | `open-meteo.com` (`api.open-meteo.com`) | `GET /v1/forecast` (`latitude`, `longitude`, `current_weather`) |
| PokeAPI | `pokeapi.co` (`api.pokeapi.co`) | `GET /api/v2/pokemon/{name_or_id}`; `GET /api/v2/pokemon` (`limit`, `offset`) |
| PyPI | `pypi.org` (`pypi.python.org`) | `GET /pypi/{project}/json` |
| Reddit | `reddit.com` (`www.reddit.com`, `oauth.reddit.com`) | `GET /r/{subreddit}/{sort}.json`; `GET /search.json` (`q`) |
| REST Countries | `restcountries.com` | `GET /v3.1/name/{name}`; `GET /v3.1/all` |
| Semantic Scholar | `semanticscholar.org` (`api.semanticscholar.org`) | `GET /graph/v1/paper/search` (`query`, `limit`) |
| Stack Exchange | `stackoverflow.com` (`api.stackexchange.com`) | `GET /2.3/search/advanced?site=stackoverflow` (`q`) |
| Stripe | `stripe.com` (`api.stripe.com`) | `GET /v1/customers`; `GET /v1/charges` |
| Wikidata | `wikidata.org` (`www.wikidata.org`) | `GET /w/api.php?action=wbsearchentities&search={search}&language=en&format=json` |
| Wikipedia | `wikipedia.org` (`*.wikipedia.org`) | `GET /w/rest.php/v1/search/page` (`q`, `limit`); `GET /api/rest_v1/page/summary/{title}` |

The paths in the table are relative to the matching API origin; inputs in
parentheses are typed query parameters. The three supplemental profiles are
GitLab, Open Library, and Stack Exchange.

For npm, `get_package` returns full package metadata without field selection.
An explicit `_select` containing only `name`, `description`, `dist-tags` or an
individual tag such as `dist-tags.latest` uses two bounded reads instead. Reify
fetches `GET /-/package/{package}/dist-tags`, then the exact version manifest
named by `latest`. The result preserves all returned tags and takes `description`
from that manifest, which can differ from the full document's most recently
published description. A missing description stays absent. Tags can change
between requests; Reify pins the second request to the version from the first
and rejects mismatched responses. The combined result has no shared cache TTL.
Both reads share a 20 second execution deadline. Each upstream response retains
the 4,194,304 byte limit. The accepted tags and manifest together, and the final
result separately, must fit within that size when serialized as JSON. These are
byte limits, not a 4 MiB memory limit. Tags remain in memory during the second
read, alongside its body buffer and parsed values. Proxy caches and serialization
can retain additional copies.
Other selections, including `versions`, `time` and `readme`, use the original
full document and can exceed the unchanged 4 MiB response limit.

The goal
`get package version manifest` selects `get_package_version`, which requests one
version manifest. Its optional `version` accepts a version or distribution tag
and defaults to `latest`. This tag does not guarantee the highest semantic version
or newest publication. A manifest may omit `description`. The existing response
limits apply to both operations.

- Hacker News: [Algolia search](https://hn.algolia.com/api) and
  [official item API](https://github.com/HackerNews/API).
- GitHub: [search](https://docs.github.com/en/rest/search),
  [repositories](https://docs.github.com/en/rest/repos/repos), and
  [repository issues](https://docs.github.com/en/rest/issues/issues).
- Linear: [GraphQL](https://linear.app/developers/graphql) and
  [filtering](https://linear.app/developers/filtering). Issue search uses a
  case-insensitive title/description filter and typed GraphQL variables.
- DummyJSON: [products](https://dummyjson.com/docs/products).
- Wikipedia: [REST search](https://www.mediawiki.org/wiki/API:REST_API/Reference)
  and [page summaries](https://www.mediawiki.org/wiki/Wikimedia_REST_API).
- Open-Meteo: [forecast API](https://open-meteo.com/en/docs).
- Reddit: [listings and search](https://www.reddit.com/dev/api/).
- Stripe: [customers](https://docs.stripe.com/api/customers/list) and
  [charges](https://docs.stripe.com/api/charges/list).
- Crates.io: [API data access](https://crates.io/data-access).
- npm: [registry package endpoints and version objects](https://github.com/npm/registry/blob/main/docs/REGISTRY-API.md#package-endpoints).
- PyPI: [JSON API](https://docs.pypi.org/api/json/).
- arXiv: [API user manual](https://info.arxiv.org/help/api/user-manual.html).
- CoinGecko: [API reference](https://docs.coingecko.com/reference/introduction).
- Frankfurter: [API documentation](https://www.frankfurter.app/docs/).
- REST Countries: [API](https://restcountries.com/).
- PokeAPI: [version 2 documentation](https://pokeapi.co/docs/v2).
- JSONPlaceholder: [guide](https://jsonplaceholder.typicode.com/guide/).
- Gutendex: [API](https://gutendex.com/).
- Semantic Scholar: [API documentation](https://api.semanticscholar.org/api-docs/).
- DuckDuckGo: [Instant Answer API](https://duckduckgo.com/api).
- Open-Elevation: [project and API](https://github.com/Jorl17/open-elevation).
- Wikidata: [entity search API](https://www.wikidata.org/w/api.php?action=help&modules=wbsearchentities).
- GitLab: [projects API](https://docs.gitlab.com/api/projects/).
- Open Library: [developer API](https://openlibrary.org/developers/api).
- Stack Exchange: [search/advanced API](https://api.stackexchange.com/docs/search-advanced).

Upstream access, authentication, availability, and rate limits still apply when
an agent executes a tool. A pre-warmed mount does not verify the live service.
