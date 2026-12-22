# Security

Crumbscan runs JavaScript of others. Therefore every scanned website counts as a possible attacker, even your
own: it could have been hacked or embed a malicious third party.

## What is protected

| Danger | Protection | Where |
|---|---|---|
| The scan orders, deletes or sends something | Forms, PUT, PATCH and DELETE never leave the browser, not even from workers. POST is only allowed while loading, as for every visitor, but never to addresses of the website that sound like an order, an account or a message. Links like logout are never opened. The only click is the one on the cookie banner. The report lists what was withheld | `src/browser/guard.rs`, `src/scope.rs`, `data/` |
| A public website accesses a router, a NAS or `localhost` | Crawler and browser only reach the network through our own proxy. It checks the IP address it then connects to. So redirecting by DNS does not help | `src/net/` |
| A vulnerability in Chromium | Chromium runs in its sandbox. With Docker, a container without privileges, with a read-only file system and without root surrounds it | `docker-compose.yml` |
| Endless pages, huge files, scripts that hang | Limits for pages, requests, file size, time, memory and processes. A tab that hangs is replaced | `src/crawl/`, `src/browser/` |
| Control characters in names manipulate a terminal or a log | Foreign text is filtered and shortened | `src/text.rs` |
| A website forges the reports of our script in the page | They are checked and limited like any foreign text. They only explain who set something. What exists is read from the browser itself | `src/browser/recording.rs` |
| Someone else uses the API | It is only reachable from your own computer, and every request needs the access token from `secrets/token`. The IDs of scans cannot be guessed | `src/api/auth.rs`, `docker-compose.yml` |
| The API is used to scan the private network | The service only accepts addresses in the private network if the operator allows them in `CRUMBSCAN_LOCAL_HOSTS`. An order cannot change that | `src/scans/mod.rs`, `src/config.rs` |
| Secrets end up in the report | Values of cookies, storage and parameters are never stored. Addresses with a password are rejected | `src/text.rs`, `src/browser/` |
| Chromium contacts Google | Requests for accounts, updates and time are switched off | `docker/chromium-policy.json` |
| A dependency has a known vulnerability | `check.sh` compares all packages with the RustSec database, `Cargo.lock` pins the versions | `deny.toml` |

Our own `unsafe` code is forbidden, and so are `unwrap` and `panic` outside of tests (`Cargo.toml`).

## What is not protected

- **Local websites:** for addresses like `shop.local`, the network protection is off, otherwise the website
  itself could not be reached. Scripts it embeds can then call other addresses in the private network as well.
  This applies to everything `CRUMBSCAN_LOCAL_HOSTS` allows.
- **A mere visit can change something, too:** if a website does something as soon as a page loads, it also does
  so during a scan. Known patterns are blocked, but nobody can guess all of them.
- **The addresses of pages are in the report**, including their parameters, because they identify the page.
- **The scan appears in statistics:** trackers, analytics and cookie banners get the same data as from a real
  visit, including "rejected" and "accepted". Otherwise they would not load what belongs in the report.
- **The browser does not identify itself as a program**, because many trackers would hide otherwise. The search
  for pages before it calls itself `crumbscan`. The scan does not bypass bans: it slows down, waits and gives
  up at some point.
- **Websites among each other:** embedded pages share a process, otherwise their requests would not be visible.
  The browser never contains real credentials.
- **Unknown vulnerabilities** in Chromium or the Linux kernel. So run `./build.sh --fresh` regularly, or keep
  your browser up to date.
- **Without Docker,** only Chromium's sandbox separates the scanned websites from your computer. Run crumbscan
  as a user of its own that can read and write nothing but its results.
- **The API does not speak HTTPS.** If it has to be reachable through a network, put a reverse proxy with HTTPS
  in front of it. The access token must never get into a browser.

## Reporting a vulnerability

Please do not open a public issue. Report it privately on GitHub instead: tab "Security", button
"Report a vulnerability".

## Sandbox

For its sandbox, Chromium needs three system calls Docker usually blocks: `clone`, `unshare` and `chroot`.
`docker/seccomp.json` is Docker's default profile plus these three.

If Chromium says "No usable sandbox", the computer does not allow user namespaces. On Ubuntu, AppArmor is often
the reason (`kernel.apparmor_restrict_unprivileged_userns`). `CRUMBSCAN_NO_SANDBOX=true` bypasses this, but it is
only meant for websites you trust.
