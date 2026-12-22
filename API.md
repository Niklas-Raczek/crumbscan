# The API

Crumbscan is a pure service without a user interface. Everything goes through these addresses:

| Request | Effect |
|---|---|
| `POST /scans` | start a scan |
| `GET /scans` | all scans with their status, the latest first |
| `GET /scans/{id}` | status of a scan |
| `GET /scans/{id}/events` | watch live (server-sent events) |
| `GET /scans/{id}/live?since=0` | the same for regular polling |
| `GET /scans/{id}/report` | the complete report, even in the middle of a scan |
| `POST /scans/{id}/stop` | stop, the results are kept |
| `DELETE /scans/{id}` | stop and delete everything |
| `GET /health` | is the service running? (no token needed) |

Every request except `/health` needs the access token from `secrets/token`:

```bash
TOKEN=$(cat secrets/token)
curl -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
     -d '{"url": "https://example.com"}' http://127.0.0.1:8090/scans
```

Points in time are milliseconds since 1970, so in JavaScript `new Date(value)`.

The service returns facts, never sentences or judgements: names, numbers and codes such as
`{"code": "http_status", "status": 404}`. An application turns them into words in its own
language. Fields called `detail` contain technical messages of the browser or the network.

Errors always look like this, with the codes `invalid_request`, `private_network`,
`too_many_scans`, `unauthorized`, `not_found` and `internal`:

```json
{ "error": { "code": "invalid_request", "message": "tabs must be between 1 and 32" } }
```

## Starting a scan

Only `url` is required. The answer (202) is the status including the `id`.

| Field | Default | Meaning |
|---|---|---|
| `url` | | the address to start with |
| `urls` | `[]` | further addresses of this website, up to 10,000. For pages that are linked nowhere, for example from the database of a CMS |
| `aliases` | `[]` | further domains of the same website. When scanning a local copy, the live domain belongs here: links to it are then rewritten to the copy |
| `language` | `en-US` | language of the simulated visitor |
| `timezone` | `Europe/Berlin` | time zone of the simulated visitor. Some banners only appear in Europe |
| `ignore_robots` | `false` | also check pages that `robots.txt` forbids. Only for your own websites |
| `js_paths` | `true` | try paths that appear as text in JavaScript |
| `common_paths` | `true` | try addresses many websites have (`data/common-paths.txt`) |
| `fast` | `false` | check only three of all pages with the same layout |
| `insecure` | `false` | accept invalid certificates |
| `max_pages` | `5000` | maximum number of pages |
| `max_variants` | `100` | maximum number of variants per page (`?page=2&sort=...`) |
| `tabs` | `6` | browser tabs open at the same time |
| `concurrency` | `8` | simultaneous requests while searching for pages |
| `timeout_seconds` | `20` | maximum duration per page |
| `stay_seconds` | `4` | minimum duration per page. A longer one finds more delayed trackers |
| `max_requests_per_minute` | `300` | never faster than this, counted at the website itself. `null` = as fast as the website allows, only for your own websites |
| `patience_seconds` | `3600` | how long the scan waits if the website accepts nothing anymore |

## Status

| Field | Meaning |
|---|---|
| `state` | `queued`, `running`, `finished`, `stopped`, `failed` or `interrupted` (the service ended) |
| `error` | why it `failed`: `unreachable`, `http_status`, `refused`, `redirects_elsewhere`, `too_many_redirects`, `private_network` or `internal` |
| `phase` | `waiting`, `starting`, `crawling` (searching for pages), `browsing` (checking them), `done` |
| `pass` | the current pass, see below |
| `percent`, `remaining_seconds` | progress and estimated remaining time, `null` as long as unknown |
| `visits_done`, `visits_planned` | checked pages over all passes. Can grow if new pages show up |
| `pages_queued` | known addresses that still have to be requested |
| `current` | pages that are open in the browser right now |
| `counts` | pages, hosts, cookies, storage, problems. `..._before_consent`: even without consent |
| `passes` | the result of every pass, including the cookie banner |
| `pace` | pace and rate limit |

A scan consists of five passes. A pass is a combination of a `moment` and a `device`:

| `moment` | The visitor ... |
|---|---|
| `before_consent` | has not touched the cookie banner. Every page is a first visit |
| `rejected` | has rejected everything and continues browsing |
| `accepted` | has accepted everything and continues browsing |

`banner` tells what happened with the cookie banner: `null` (no decision in this pass) or a `status`
of `clicked`, `failed` (there is one, but it could not be operated) or `not_found`. The `name` is
`null` if no rule knows the banner and it was recognised by its text.

### Pace and rate limit

Only requests to the website itself count, not those to third parties.

| Field in `pace` | Meaning |
|---|---|
| `requests_last_minute`, `requests_total` | requests the website has accepted |
| `allowed_per_minute` | current brake, `null` = full speed |
| `paused_until` | set while the scan pauses because of the website |
| `limit` | `null` as long as no limit was noticed. Otherwise `hits` (how often), `measured_per_minute` (what got through before the website refused), `is_rough` (measured only briefly), `reason` and `last_hit_at` |
| `announced` | what the website itself says about its limit, e.g. `x-ratelimit-limit: 60` |
| `gave_up` | the website accepted nothing for longer than `patience_seconds` |

Without a clear statement, so with status 403 instead of 429, the scan only waits a quarter of this
time. Such bans rarely lift by themselves.

## Watching live

`/events` sends an event every second, always with the same structure:

```json
{ "revision": 412, "status": {}, "pages": [], "hosts": [], "resources": [], "cookies": [],
  "storage": [], "api_calls": [], "events": [] }
```

- `snapshot`: the whole state. Comes when connecting and once more at the end. Discard everything old.
- `update`: the new status, and only the entries that are new or have changed. They replace the old
  entry with the same `id`.
- `end`: the scan is over, close the connection.

Whoever leaves and comes back simply connects again and has the current state at once. The service
does not have to remember anything for this, and there can be any number of viewers.

The entries are the same as in the report, with one difference: instead of all pages, they contain
`page_counts` (number of pages per moment) and an `example_page`.

### Example of a user interface

The access token must never get into a browser, because it allows starting and deleting everything.
So a user interface needs a small backend of its own that knows the token, checks the login and
passes requests on. `/live` is the easiest way for that, especially with PHP: it is an ordinary
request and does not keep a connection open.

```js
let revision = 0;
const hosts = new Map();

async function refresh() {
    const view = await (await fetch(`/my-backend/live?since=${revision}`)).json();
    revision = view.revision;
    for (const host of view.hosts) hosts.set(host.id, host);
    render(view.status, hosts);
    if (["queued", "running"].includes(view.status.state)) setTimeout(refresh, 1000);
}
refresh();
```

`since=0` always returns everything, also for a finished scan.

## Report

| Field | Content |
|---|---|
| `schema` | version of this format, currently `1` |
| `is_finished` | the scan ran to its end |
| `is_complete` | everything that was found could also be checked. If not, see "Gaps" |
| `is_truncated` | there were more findings than the report has room for |
| `passes` | the passes with their `pages`, and where the banner came back (`banner_returned`) |
| `pages`, `hosts`, `resources`, `cookies`, `storage`, `api_calls` | the findings, see below |
| `notes` | what attracted attention but is not a finding |
| `events` | the course of the scan |
| `pace` | see above |

Every finding has an `id` and tells where it occurred:

```json
{ "first_seen": "before_consent", "devices": ["desktop", "mobile"],
  "pages": { "before_consent": [0, 3], "accepted": [0, 1, 2, 3] } }
```

The numbers are IDs from the list `pages`. With them, the application can answer both questions:
which pages does this cookie occur on, and which cookies does this page have?

### `pages`

`url`, how the page was discovered (`source`), `found_on`, `checked_in_browser` and `problems`.

`source` is `start`, `given` (from `urls`), `sitemap`, `link`, `hint` (`onclick`, `data-href` or
JavaScript), `robots`, `rendered` (a link created in the browser), `wordpress` or `guess`.

### `hosts`

Every host, including the website itself.

| Field | Meaning |
|---|---|
| `relation` | `website`, `subdomain` or `third_party` |
| `state` | `connected`, `prevented` (the browser did not allow it) or `in_code` (only mentioned in the source code, never loaded) |
| `cname` | the third party a subdomain of the website points to by DNS |
| `types`, `methods` | what was requested, and how |
| `found_in` | files of the website that mention this host |
| `has_more_resources` | there were more resources than listed |

### `resources`

The single requests, by address, type and status. Values of parameters are replaced with `…`.

| Field | Meaning |
|---|---|
| `type` | `script`, `stylesheet`, `image`, `font`, `iframe`, `xhr`, `fetch`, `ping`, `websocket`, `preconnect`, `preflight`, `webrtc`, ... `connection`: only the proxy saw it |
| `status` | `requested`, `prevented` (by the browser, see `prevented_by`, e.g. `csp`) or `withheld` (stopped by the scanner, see [SECURITY.md](SECURITY.md); a visitor would have sent it) |
| `initiators` | what caused the request: `type` (`parser`, `script`, `redirect`, `preload`, `worker`, `other`) and `stack` |

A `stack` lists the files that led to it, the innermost one first. `"page"` is the page itself. This
shows which script has to be blocked so that a cookie or a connection disappears.

Of the website's own requests, only those are listed that run code, embed something or could transfer
data. Of images and fonts, there are up to 20 examples per host.

### `cookies`

`name`, `domain`, `path`, `relation`, `lifetime_seconds` (`null` = until the browser is closed), `size`,
`http_only`, `secure`, `same_site`, `partitioned` and `set_by`: either
`{"type": "response", "url": "..."}` (`"page"` is the page itself) or `{"type": "script", "stack": ["..."]}`. The value is never stored.

Random parts of names, such as session IDs and hashes, are replaced with `…`: a run of at least 16 letters,
digits, `_` and `-` that contains digits. So `wp_woocommerce_session_8f3a…` becomes
`wp_woocommerce_session_…`, and a cookie that gets a new name on every visit appears only once. This applies to
`storage` as well.

### `storage`

Names in `local_storage`, `session_storage` and `indexed_db` (`store`), with their `origin`,
`relation` and `set_by`. The latter is empty if the scan could not observe it.

### `api_calls`

Browser functions that reveal something about the device, for example `HTMLCanvasElement.toDataURL`,
and the `stack` of files that called them. Many websites use them for harmless purposes as well.

### Gaps

If `is_complete` is `false`, the gaps are listed here:

| Place | Content |
|---|---|
| `pages[].problems` | pages that could not be checked, or not completely: `http_status`, `load_failed`, `timeout`, `unresponsive`, `refused`, `not_checked`, `unassigned_requests`, `browser_error` |
| `passes[].blocked`, `passes[].error` | passes that were aborted |
| `notes.refused_pages`, `notes.refused_files` | addresses at which the website turned the scan away |
| `notes.blocked_by_robots` | pages that `robots.txt` forbids |
| `notes.page_limit_reached`, `notes.unvisited` | `max_pages` was too small |
| `notes.blocked` | the website has locked out the scan |
| `notes.sitemap_limit_reached` | there were more than 200 sitemaps |
| `notes.throttled_third_parties` | third parties that throttled requests |

Also in `notes`, but not a gap: `skipped_dangerous` (links like logout, never opened),
`broken_links`, `sitemap_redirects`, `foreign_sitemaps`, `same_page_everywhere`, `skipped_variants`
and `private_targets` (addresses in the private network the website tried to reach).
