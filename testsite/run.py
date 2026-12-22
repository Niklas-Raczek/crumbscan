"""Starts all test scans through the API, watches them live and saves the results."""
import json
import os
import subprocess
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

BASE = os.environ["CRUMBSCAN_URL"]
RESULTS = Path(__file__).parent / ".results"
TOKEN = (RESULTS / "token").read_text().strip()
KINDS = ("pages", "hosts", "resources", "cookies", "storage", "api_calls", "events")


def call(method, path, body=None, stream=False):
    request = urllib.request.Request(BASE + path, method=method, data=body and json.dumps(body).encode())
    request.add_header("Authorization", f"Bearer {TOKEN}")
    request.add_header("Content-Type", "application/json")
    response = urllib.request.urlopen(request, timeout=60)
    if stream:
        return response
    text = response.read().decode()
    return json.loads(text) if text else None


def save(name, value):
    (RESULTS / f"{name}.json").write_text(json.dumps(value, ensure_ascii=False))


def wait_for_service():
    for _ in range(50):
        try:
            return call("GET", "/health")
        except (urllib.error.URLError, ConnectionError):
            time.sleep(0.2)
    raise SystemExit("The service does not start")


def start(url, **options):
    defaults = {"insecure": True, "timeout_seconds": 5, "patience_seconds": 600, "max_requests_per_minute": None}
    return call("POST", "/scans", {"url": url, **defaults, **options})["id"]


class Viewer(threading.Thread):
    """Rebuilds the state the way a user interface would: first everything, then only what is new."""

    def __init__(self, scan_id):
        super().__init__(daemon=True)
        self.path = f"/scans/{scan_id}/events"
        self.data = {}
        self.states = []
        self.updates = 0
        self.final = self.end = None
        self.start()

    def run(self):
        name = None
        for raw in call("GET", self.path, stream=True):
            line = raw.decode().rstrip("\n")
            if line.startswith("event: "):
                name = line[7:]
            elif line.startswith("data: "):
                if name == "end":
                    self.end = line[6:]
                    return
                self.receive(name, json.loads(line[6:]))

    def receive(self, name, view):
        status = view["status"]
        by_id = {kind: {entry["id"]: entry for entry in view[kind]} for kind in KINDS}
        if name == "snapshot" and self.data and status["state"] != "running":
            self.final = by_id
            return
        if name == "snapshot":
            self.data = {kind: {} for kind in KINDS}
        else:
            self.updates += 1
        for kind in KINDS:
            self.data[kind].update(by_id[kind])
        self.states.append(status)


wait_for_service()
scans = {
    "main": start("https://main.test", stay_seconds=1, aliases=["live.test"], urls=["https://main.test/given.html"]),
    # Only one tab: after the page that hangs, all others must still work.
    "all": start("https://main.test", stay_seconds=1, aliases=["live.test"], ignore_robots=True, tabs=1),
    "private": start("http://public.example", stay_seconds=1, common_paths=False),
    "banner": start("https://banner.test", common_paths=False),
    "locked": start("https://locked.test", stay_seconds=1, tabs=1, patience_seconds=20),
    "limited": start("https://limited.test", stay_seconds=1, common_paths=False),
    "wordpress": start("https://wordpress.test", stay_seconds=1, language="ja-JP", timezone="Asia/Tokyo"),
}
stopped = start("https://banner.test", stay_seconds=60, common_paths=False)
viewers = {name: Viewer(scan_id) for name, scan_id in scans.items()}
late = None

while True:
    states = {name: call("GET", f"/scans/{scan_id}") for name, scan_id in scans.items()}
    if late is None and states["banner"]["visits_done"] >= 2:
        # The page was opened again: a second viewer joins in the middle of the scan.
        late = Viewer(scans["banner"])
        save("partial", call("GET", f"/scans/{scans['banner']}/report"))
    if all(state["state"] not in ("queued", "running") for state in states.values()):
        break
    time.sleep(1)

# The other scan is still running. It must end at once and keep what it has.
before = time.time()
call("POST", f"/scans/{stopped}/stop")
while (status := call("GET", f"/scans/{stopped}"))["state"] == "running":
    time.sleep(0.2)
save("stopped", {**status, "seconds_to_stop": time.time() - before})

for name, viewer in [*viewers.items(), ("late", late)]:
    viewer.join(20)
    save(f"{name}.live", {"data": viewer.data, "final": viewer.final, "end": viewer.end,
                          "updates": viewer.updates, "states": viewer.states})

# A restart in the middle of a scan: everything must still be there.
interrupted = start("https://banner.test", stay_seconds=60)
time.sleep(5)
subprocess.run(["docker", "compose", "restart", "crumbscan"], check=True, capture_output=True)
BASE = "http://" + subprocess.run(["docker", "compose", "port", "crumbscan", "8080"],
                                  check=True, capture_output=True, text=True).stdout.strip()
wait_for_service()
save("restart", {"list": {entry["id"]: entry["state"] for entry in call("GET", "/scans")["scans"]},
                 "scans": scans, "stopped": stopped, "interrupted": interrupted})
for name, scan_id in scans.items():
    save(name, call("GET", f"/scans/{scan_id}/report"))
    save(f"{name}.status", call("GET", f"/scans/{scan_id}"))
