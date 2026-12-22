"""Compares the reports with what is hidden in the test websites."""
import json
import re
from pathlib import Path

RESULTS = Path(__file__).parent / ".results"
failed = 0


def load(name):
    return json.loads((RESULTS / f"{name}.json").read_text())


class Report:
    """A report with its entries by name and with addresses instead of page IDs."""

    def __init__(self, name):
        self.raw = raw = load(name)
        self.urls = [page["url"] for page in raw["pages"]]
        self.pages = {page["url"]: page for page in raw["pages"]}
        self.hosts = {entry["host"]: entry for entry in raw["hosts"]}
        self.cookies = {entry["name"]: entry for entry in raw["cookies"]}
        self.notes = raw["notes"]
        self.passes = raw["passes"]
        self.problems = {url: {problem["code"] for problem in page["problems"]}
                         for url, page in self.pages.items() if page["problems"]}

    def connected(self):
        return {host for host, entry in self.hosts.items()
                if entry["state"] == "connected" and entry["relation"] == "third_party"}

    def types(self, host):
        return self.hosts.get(host, {}).get("types", [])

    def where(self, entry):
        """On which pages, at which moment?"""
        return {moment: [self.urls[page] for page in pages] for moment, pages in entry["pages"].items()}

    def when(self, host):
        """At which moments does this host occur, and on which devices?"""
        entry = self.hosts.get(host)
        return entry and (sorted(entry["pages"]), sorted(entry["devices"]))

    def resource(self, url):
        found = [entry for entry in self.raw["resources"] if entry["url"] == url]
        return found[0] if len(found) == 1 else found


def visits(word):
    return sorted({line for line in access if word in line})


def check(name, actual, expected):
    global failed
    ok = actual == expected
    failed += not ok
    print(("ok      " if ok else "WRONG   ") + name)
    if not ok:
        print(f"          is:     {actual}\n          should: {expected}")


raw = (RESULTS / "access.log").read_text().splitlines()
access = [line for line in raw if re.match(r"[A-Z]+ [a-z.-]+/", line)]
main, everything, private = Report("main"), Report("all"), Report("private")
banner, locked, limited, wordpress = Report("banner"), Report("locked"), Report("limited"), Report("wordpress")
MAIN, TRACKER = "https://main.test", "https://tracker.test"

print("-- Does it find everything?")
check("all pages", {url.removeprefix(MAIN): page["source"] for url, page in main.pages.items()}, {
    "/": "start", "/about.html": "link", "/onclick.html": "hint", "/only-by-js.html": "rendered",
    "/only-sitemap.html": "sitemap", "/list.html?sort=a": "link", "/list.html?sort=b": "link",
    "/worker.html": "link", "/hangs.html": "link", "/fingerprint.html": "link",
    "/route-in-js.html": "hint", "/given.html": "given", "/newsletter": "guess",
})
check("forbidden page only with ignore_robots", (f"{MAIN}/forbidden.html" in everything.pages, main.notes["blocked_by_robots"]),
      (True, [f"{MAIN}/forbidden.html"]))
check("WordPress reveals a page that is linked nowhere", wordpress.pages["https://wordpress.test/hidden.html"]["source"], "wordpress")
check("data addresses in scripts are not mistaken for pages", visits("/api/v1"), [])
check("guessed addresses that do not exist are not reported", list(wordpress.notes["broken_links"]), [])
check("third parties", main.connected(), {
    "tracker.test", "fonts.test", "cdn.test", "deep.test", "pre.test", "socket.test", "stun.test",
    "worker.test", "shared.test", "service.test", "beacon.test", "secret.test"})
check("a connection only the proxy sees", main.types("secret.test"), ["connection"])
check("Chromium itself contacts nobody", [host for host in banner.hosts if not host.endswith(".test")], [])
check("font from an imported stylesheet", "font" in main.types("fonts.test"), True)
check("dead link despite status 200", main.notes["broken_links"],
      {f"{MAIN}/nothing-here.html": {"code": "soft404", "found_on": f"{MAIN}/"}})
check("a page refused by a bot protection is unchecked, not broken", main.notes["refused_pages"],
      {f"{MAIN}/protected.html": {"code": "bot_protection", "status": 400, "name": "Kasada"}})
check("a file that is always refused is in the report", main.notes["refused_files"],
      {f"{MAIN}/always-503.js": {"code": "http_status", "status": 503}})
check("and does not slow down the whole scan", main.raw["pace"]["allowed_per_minute"], None)
check("outdated sitemap entry", main.notes["sitemap_redirects"], {f"{MAIN}/old.html": f"{MAIN}/about.html"})
check("storage", {(entry["store"], entry["origin"], entry["name"]) for entry in main.raw["storage"] if "red" not in entry["name"]},
      {("local_storage", MAIN, "visit"), ("session_storage", MAIN, "short"), ("indexed_db", MAIN, "database"),
       ("local_storage", TRACKER, "frame_id")})
check("only in the source code", {host: entry["found_in"] for host, entry in main.hosts.items() if entry["state"] == "in_code"},
      {"later.test": [f"{MAIN}/click.js"]})
check("prevented by the website's own policy", (main.hosts["csp.test"]["state"], main.resource("https://csp.test/prevented.png")["prevented_by"]),
      ("prevented", "csp"))

print("-- Does it know who is behind it?")
check("cookies and who sets them", {name: (entry["domain"], entry["relation"], entry["set_by"]) for name, entry in main.cookies.items()}, {
    "_ga": ("main.test", "website", [{"type": "script", "stack": ["page"]}]),
    "_pk_id": ("main.test", "website", [{"type": "script", "stack": [f"{MAIN}/stats/stats.js"]}]),
    "visitor_id": ("tracker.test", "third_party", [{"type": "response", "url": f"{TRACKER}/frame.html"}])})
check("cookies belong to the pages that set them", (main.where(main.cookies["_ga"]), main.where(main.cookies["_pk_id"])),
      ({"before_consent": [f"{MAIN}/only-by-js.html"]}, {"before_consent": [f"{MAIN}/"]}))
check("storage and who uses it", {entry["name"]: entry["set_by"] for entry in main.raw["storage"] if entry["name"] in ("visit", "frame_id", "database")}, {
    "visit": [{"type": "script", "stack": ["page"]}], "database": [{"type": "script", "stack": ["page"]}],
    "frame_id": [{"type": "script", "stack": [f"{TRACKER}/frame.html"]}]})
own_tracker = main.resource(f"{MAIN}/stats/stats.php?visitor=…")
check("a tracker on the website's own domain", (own_tracker["methods"], own_tracker["initiators"]),
      (["POST"], [{"type": "script", "stack": [f"{MAIN}/stats/stats.js"]}]))
check("and the third party that loaded it", main.resource(f"{MAIN}/stats/stats.js")["initiators"],
      [{"type": "script", "stack": [f"{TRACKER}/manager.js"]}])
check("a stylesheet that loads a font", main.resource("https://fonts.test/a.woff2")["initiators"],
      [{"type": "parser", "stack": ["https://fonts.test/font.css"]}])
check("fingerprinting", {(entry["api"], *entry["stack"]) for entry in main.raw["api_calls"]}, {
    (name, f"{TRACKER}/fingerprint.js") for name in (
        "HTMLCanvasElement.toDataURL", "WebGLRenderingContext.getParameter", "OfflineAudioContext.startRendering", "RTCPeerConnection")})
check("WebRTC server", [main.resource("stun:stun.test:3478")[key] for key in ("type", "status")], ["webrtc", "withheld"])

print("-- Does it tell apart before the click, after rejecting and after accepting?")
ALWAYS, BOTH = ["accepted", "before_consent", "rejected"], ["desktop", "mobile"]
for name, host, expected in [
    ("delayed tracker", "delayed.test", (ALWAYS, BOTH)),
    ("tracker after the answer to a POST", "reloaded.test", (ALWAYS, BOTH)),
    ("tracker on mouse movement", "mouse.test", (ALWAYS, BOTH)),  # on the phone with the click on the banner
    ("tracker on scrolling", "wheel.test", (ALWAYS, ["desktop"])),
    ("tracker on touch", "finger.test", (["accepted", "before_consent"], ["mobile"])),
    ("tracker only on the phone", "phone-only.test", (["accepted", "before_consent"], ["mobile"])),
    ("connection without a file (preconnect)", "silent.test", (ALWAYS, BOTH)),
    ("tracker only after consent", "only-after-yes.test", (["accepted"], BOTH)),
    ("tracker despite rejection", "despite-no.test", (["rejected"], ["desktop"])),
    ("request only at the moment of consent", "once-yes.test", (["accepted"], BOTH)),
    ("request only at the moment of rejection", "once-no.test", (["rejected"], ["desktop"])),
]:
    check(name, banner.when(host), expected)
check("cookie only after consent", {name: list(entry["pages"]) for name, entry in banner.cookies.items()}, {"_fbp": ["accepted"]})
check("real page with the title of the error page", set(banner.pages), {"https://banner.test/", "https://banner.test/second.html"})
check("banner clicked in every pass", [entry["banner"] and entry["banner"]["status"] for entry in banner.passes],
      [None, None, "clicked", "clicked", "clicked"])
check("a link for changing the consent is no banner", (visits("wrong-click"), [entry["banner_returned"] for entry in banner.passes]), ([], [[]] * 5))
check("banner in another language", [wordpress.when("japanese-yes.test"), wordpress.when("japanese-no.test")],
      [(["accepted"], BOTH), (["rejected"], ["desktop"])])
check("without a banner, the report says so", [entry["banner"] for entry in main.passes if entry["banner"]], [{"status": "not_found"}] * 3)
check("language and time zone of the visitor", {line for line in access if "locale.test" in line},
      {"GET locale.test/ja-JP+ja+en/Asia/Tokyo"})
check("the same language in every request", {line.split("[")[1] for line in visits("wordpress.test/")}, {"ja-JP,ja;q=0.9,en;q=0.8]"})

print("-- Does it change nothing?")
for host in ("tracker", "worker", "shared", "service", "beacon"):
    check(f"POST to {host}.test noticed", "POST" in main.hosts.get(f"{host}.test", {}).get("methods", []), True)
check("data only goes to trackers and harmless addresses of the website", {line.split("?")[0] for line in visits("POST")}, {
    "POST tracker.test/collect", "POST worker.test/send", "POST shared.test/send", "POST service.test/send",
    "POST beacon.test/data", "POST report.test/c", "POST banner.test/graphql", "POST main.test/stats/stats.php"})
check("never DELETE or PUT", visits("DELETE") + visits("PUT"), [])
check("what was withheld is in the report",
      sorted((*entry["methods"], entry["url"]) for entry in banner.raw["resources"] if entry["status"] == "withheld"), [
          ("DELETE", "https://banner.test/entry/1"), ("POST", "https://banner.test/contact"), ("POST", "https://banner.test/order/new")])
check("dangerous links are never called, in no language",
      [line for word in ("logout", "addToCart", "d%C3%A9connexion", "wyloguj", "%E3", "%D0", "sepete") for line in visits(word)], [])
check("but they are reported", len(main.notes["skipped_dangerous"]), 7)
check("live website never called", visits("live.test"), [])
check("popup never opened", visits("popup"), [])

print("-- Does it withstand malicious websites?")
for name, report in (("6 tabs", main), ("1 tab", everything)):
    check(f"only the page that hangs reports a problem ({name})", set(report.problems), {f"{MAIN}/hangs.html"})
check("every locked page is in the report", set(locked.notes["refused_pages"]),
      {f"https://locked.test/locked/{n}" for n in range(1, 31)})
check("locked pages are no ban of the whole website", locked.notes["blocked"], False)
check("the ban of the browser is reported in every pass", {entry["blocked"] for entry in locked.passes}, {True})
check("every unchecked page is in the report", set(locked.problems), set(locked.pages))
check("it stops when it is banned", len([line for line in raw if "GET locked.test/page" in line]) < 20, True)
names = [entry["name"] for entry in main.raw["storage"]]
check("no control characters", any(ord(char) < 32 for name in names for char in name), False)
check("private network never reached", visits("intern.example"), [])
check("attempts to reach it are reported", private.notes["private_targets"], ["127.0.0.1", "intern.example"])
check("public hosts stay reachable", visits("GET cdn.example"), ["GET cdn.example/allowed-http.png", "GET cdn.example/allowed.png"])

print("-- Does it slow down instead of giving up?")
pace = limited.raw["pace"]
check("all pages found and checked despite the limit", {url: page["checked_in_browser"] for url, page in limited.pages.items()},
      {"https://limited.test/": True, **{f"https://limited.test/page/{n}": True for n in range(1, 9)}})
check("nothing was left open", (limited.problems, limited.notes["refused_pages"], limited.raw["is_complete"]), ({}, {}, True))
check("its own files arrived as well", len(limited.hosts["after-file.test"]["pages"]["before_consent"]), 8)
check("limit recognised and roughly measured", (pace["limit"]["hits"] >= 1, 30 <= pace["limit"]["measured_per_minute"] <= 120), (True, True))
arrived = [line for line in raw if line.startswith("GET limited.test/")]
refused = [line for line in raw if '" 429 ' in line]
check("counts only what really reached the server", pace["requests_total"], len(arrived) - len(refused))
check("uses what the website says", pace["announced"], "x-ratelimit-limit: 60")
check("in the end, the pace is below the limit", pace["allowed_per_minute"] <= 66, True)

print("-- Is the live view right?")
IDENTITY = {"pages": ("url",), "hosts": ("host",), "resources": ("url", "type", "status"), "cookies": ("name", "domain", "path"),
            "storage": ("store", "origin", "name"), "api_calls": ("api", "stack"), "events": ("code", "at")}
reports = {"main": main, "all": everything, "private": private, "banner": banner, "limited": limited, "locked": locked,
           "wordpress": wordpress, "late": banner}
for name, report in reports.items():
    live = load(f"{name}.live")
    for kind, keys in IDENTITY.items():
        def identify(entries):
            return {str(entry["id"]): [entry[key] for key in keys] for entry in entries}
        seen, final = (identify(live[state][kind].values()) for state in ("data", "final"))
        check(f"{name}: {kind} are never wrong and complete in the end",
              ({key for key in seen if seen[key] != final.get(key)}, final), (set(), identify(report.raw[kind])))
live = load("banner.live")
check("findings appear while the scan is running", live["updates"] > 10 and 0 < live["states"][20]["counts"]["third_party_hosts"], True)
check("progress increases", (live["states"][-1]["percent"] or 0) > 60, True)
check("in the end it says 100 percent", [load(f"{name}.status")["percent"] for name in ("main", "banner", "limited")], [100] * 3)
check("open pages are visible", any(state["current"] for state in live["states"]), True)
check("pauses are visible", any(state["pace"]["paused_until"] for state in load("limited.live")["states"]), True)
check("who joins later sees everything at once", load("late.live")["states"][0]["counts"]["third_party_hosts"] > 0, True)
check("the end is announced", {load(f"{name}.live")["end"] for name in reports}, {"finished"})
partial = load("partial")
check("the report is available in the middle of a scan", (partial["is_finished"], partial["is_complete"], len(partial["hosts"]) > 0),
      (False, False, True))

print("-- Does it withstand being stopped and restarted?")
stopped, restart = load("stopped"), load("restart")
check("stopped, findings kept", (stopped["state"], stopped["counts"]["pages"], stopped["seconds_to_stop"] < 15), ("stopped", 2, True))
check("after the restart, everything is still there", {name: restart["list"][scan_id] for name, scan_id in restart["scans"].items()},
      {name: "finished" for name in restart["scans"]})
check("an interrupted scan is marked", restart["list"][restart["interrupted"]], "interrupted")
raise SystemExit(failed > 0)
