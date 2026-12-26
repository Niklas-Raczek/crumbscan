# Crumbscan

Collects all cookies, browser storage and connections (Google Fonts, trackers, CDNs ...) on all pages
of a website: before consent, after rejecting and after accepting. Nothing has to be embedded in the
website.

Crumbscan only collects facts. It does not judge them and speaks no language except JSON. What a finding
means is up to the application you build on top of it.

Early version: the API and the format of the report can still change. Every report names its `schema`.

## Running it

Crumbscan is a single program that offers a REST API. All it needs is Chromium or Google Chrome. Host it
however you like: Docker is one way, not a requirement.

### With Docker

```bash
./build.sh          # once, and after every change of the code
./start.sh          # starts the service at http://127.0.0.1:8090
```

The first start creates the access token in `secrets/token`. The results are stored in `results/`.
crumbscan runs as the owner of that folder, never as root. If you use `docker compose` without
`start.sh`, set `CRUMBSCAN_UID` and `CRUMBSCAN_GID` to the owner of `results/` (default `1000`).
The Docker setup adds a second wall around Chromium: no privileges, a read-only file system and a
seccomp profile. `./build.sh --fresh` gets the latest Chromium. Do this about once a month, because
Chromium constantly receives security updates. Then run `./start.sh`.

### Without Docker

You need Rust 1.90 or newer and Chromium or Google Chrome. Tested on Linux.

```bash
cargo build --release
mkdir -p secrets && (umask 077 && openssl rand -hex 32 > secrets/token)
CRUMBSCAN_TOKEN_FILE=secrets/token ./target/release/crumbscan
```

The service now runs at http://127.0.0.1:8080. Keep your browser up to date, and do not run crumbscan as
root, because Chromium's sandbox does not work for root. Without Docker, that sandbox is the only wall between
the scanned websites and your computer: [SECURITY.md](SECURITY.md) explains what this means. The program
is self-contained, so you can copy `target/release/crumbscan` anywhere and run it with systemd, in a
container of your own or in any other way.

### Settings

All settings are environment variables. `crumbscan --help` shows them as command-line options as well.

| Variable | Default | Meaning |
|---|---|---|
| `CRUMBSCAN_TOKEN_FILE` | required | file with the access token for the API, at least 32 characters |
| `CRUMBSCAN_LISTEN` | `127.0.0.1:8080` | address and port of the API |
| `CRUMBSCAN_DATA` | `results` | folder for the results |
| `CRUMBSCAN_LOCAL_HOSTS` | none | hosts in your own network that may be scanned, see below |
| `CRUMBSCAN_MAX_SCANS` | `1` | scans at the same time. Others wait in line |
| `CRUMBSCAN_NO_SANDBOX` | `false` | starts Chromium without its sandbox, see [SECURITY.md](SECURITY.md) |
| `CHROME` | found automatically | path to Chromium or Chrome |

`./start.sh` takes `CRUMBSCAN_PORT` (default `8090`) for the port on your computer.

## Usage

To start a scan and read its report (port 8090 with Docker, 8080 without):

```bash
auth="Authorization: Bearer $(cat secrets/token)"
curl -H "$auth" -H 'Content-Type: application/json' -d '{"url": "https://example.com"}' http://127.0.0.1:8090/scans
curl -H "$auth" http://127.0.0.1:8090/scans/ID/report
```

[API.md](API.md) describes the live view, the report and all options. The results survive a restart.
Running scans are saved every 30 seconds.

Please only scan websites you are allowed to scan.

### Scanning a local copy

```json
{ "url": "http://shop.local", "aliases": ["shop.example"], "ignore_robots": true }
```

`aliases` contains the live domain, so that the scan never leaves the copy. A public website must never reach
your own network, so local addresses have to be allowed with `CRUMBSCAN_LOCAL_HOSTS`. With Docker, put this in a
`docker-compose.override.yml`:

```yaml
services:
  crumbscan:
    environment:
      CRUMBSCAN_LOCAL_HOSTS: local # everything that ends with .local
    extra_hosts: ["shop.local:host-gateway"]
```

## How it finds all pages

1. Sitemaps and `robots.txt`
2. Every link on every page it finds, on and on until there is nothing new
3. Paths in `onclick`, `data-href` and JavaScript files
4. Links that only JavaScript creates in the browser
5. WordPress: its public list of all pages, posts and products
6. About 270 addresses many websites have, such as `/login` or `/newsletter`

Images, PDFs and other files are skipped. Stylesheets and scripts are searched for addresses.

No crawler in the world can find a page that is not mentioned anywhere. If you know such addresses, for
example from the database of your CMS, pass them along as `urls`.

## How it checks the pages

Every page is opened in a real Chromium, in several passes:

| Pass | Pages |
|---|---|
| no click: every page is a first visit, without cookies and with empty storage | all |
| rejected: a visitor rejects everything and continues browsing | all |
| accepted: a visitor accepts everything and continues browsing | all |
| no click, and accepted, on a phone | one per layout |

On every page it moves the mouse, scrolls, presses a key and waits for a while, because many trackers
only load after that. It operates cookie banners with the rules of
[autoconsent](https://github.com/duckduckgo/autoconsent) (`vendor/autoconsent`) and recognises unknown ones
by their text, in about 40 languages. `./update-banner-rules.sh` gets the latest rules.

To make sure that nothing gets lost silently, it checks itself: all traffic passes through its own proxy,
and every host only the proxy has seen appears in the report as well. So does everything that could not be
checked, and every subdomain that points to a third party by DNS.

For every finding, the report names the chain of files that caused it. This shows what has to be blocked.

## When the website slows it down

By default, the scan sends at most 300 requests per minute to the website, about as many as a quick human
visitor. Faster scans look like an attack to many websites, and their protection then blocks your IP address
for a while. On your own websites, `"max_requests_per_minute": null` lets it run as fast as the website allows.

If the website reports a limit (status 429 or 503), the scan does not give up but slows down:

1. It pauses for as long as the website demands, at least 5 seconds. If that does not help, the pause
   doubles, up to 10 minutes.
2. It has measured how many requests per minute got through until then, and continues below that.
3. If that goes well for a while, it carefully gets faster again but stays below the measured limit.

Pages that were refused get another try. If only a file was missing because of the limit, the page is opened
again. If a single address always answers with 429 or 503, even at a calm pace, it is the fault of this
address: it goes into the report, and the scan continues at its normal speed. Many pages with status 403 in a
row can be a ban: then it pauses and uses the start page to find out. It only gives up if the website accepts
nothing at all for an hour (`patience_seconds`). The report lists what was left open.

## Security

The scan never submits forms and never opens anything that sounds like ordering or deleting. Chromium runs
in its sandbox, and a public website cannot reach your private network. [SECURITY.md](SECURITY.md) describes
all protective measures and their limits.

## Limits

- The only click is the one on the cookie banner. What loads after any other click, such as a video or a
  chat, appears as a host with the state `in_code` at best.
- Pages behind a login and an order with a filled cart are not checked.
- Rotating ads show other providers on every visit. The scan sees a sample.
- The scan does not bypass bot protection. Such pages are listed as unchecked. On your own websites, add the
  scanner to the allowlist.
- Who set a cookie or an entry in the storage is observed by a script inside of the page. It does not run in
  workers, does not notice `localStorage.name = value`, and a website could detect it. The cookies and entries
  themselves are always read from the browser.
- WebSockets opened by a shared worker or a service worker are only reported as a `connection`, without a page.

## Structure

An order passes through these files roughly from top to bottom:

| File | Task |
|---|---|
| `src/main.rs`, `src/config.rs` | start and settings of the service |
| `src/api/` | REST API: access, addresses, live stream |
| `src/request.rs` | an order with its options |
| `src/scans/` | queue, running scans, storing on the disk |
| `src/scanner.rs` | the course of a scan |
| `src/live.rs` | current state: progress, report, events |
| `src/codes.rs` | everything the scan has to say, as codes |
| `src/pace.rs`, `src/refusal.rs` | recognises limits and bans and slows down |
| `src/scope.rs` | What belongs to the website? Which links are dangerous? |
| `src/pass.rs` | the passes |
| `src/net/` | proxy: protects the private network and remembers every host |
| `src/crawl/` | finds all pages: queue, `robots.txt`, requests |
| `src/extract.rs` | extracts links and addresses from HTML, CSS and JS |
| `src/picker.rs` | selects which pages are opened in the browser |
| `src/browser/` | controls Chromium: tabs, banners, behaviour of the visitor, write protection, recording |
| `src/report/` | the report, which grows during the scan, and its live view |
| `data/` | word lists: dangerous links, sensitive targets, common paths |

The word lists in `data/` and `src/browser/unknown_banner.js` cover many languages. Is yours missing
something? Additions are welcome.

## Developing

```bash
./check.sh          # formatting, lints, unit tests, dependencies and the test websites
```

`check.sh` runs everything in Docker, so Rust does not have to be installed. With Rust, `cargo clippy` and
`cargo test` work directly. `testsite/` contains small websites full of traps. The test scans them and checks
whether everything is found and every protective measure holds. It needs Docker.

## License

[MIT](LICENSE). Two parts come from others and keep their licenses:

- `vendor/autoconsent/`: [autoconsent](https://github.com/duckduckgo/autoconsent) by DuckDuckGo, MPL-2.0
- `docker/seccomp.json`: Docker's default seccomp profile, Apache-2.0, see `docker/README.md`
