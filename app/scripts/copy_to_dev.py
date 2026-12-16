#!/usr/bin/env python3
"""Copies one cloud project from prod into dev, so a dev build can work on a
real project without touching the team's (Oct 31: dev and prod split, "copy
real projects in for testing"):

    just copy-to-dev --list              prod's projects, newest first
    just copy-to-dev <project id|name>   copy it (again: dev's copy is replaced)
    just copy-to-dev <...> --dry-run     what it would copy, nothing written
    just copy-to-dev <...> --force       even when it's open in a dev Edit (its changes there are lost)
    just copy-to-dev <...> --home DIR    the Edit home whose sign-in is used (default ~/.edit-dev)

What goes, through the two relays as the person signed in to the dev home (an
Edit's own sign-in, renewed here as Edit renews it; no secrets): the project's
body and card (dev's D1, through dev's `edit:commitProject`), first, so it
opens at once; its footage's registry rows (`editMedia`, dev's
`edit:putMedia`); and the few R2 files a project owns that it names (not its
exports or reviews: dev makes its own) and its research
(`edit/research/projects/<id>/`).

What doesn't (Sphe, Dec 16: 99 GB of dev's R2 in a week, hours per
compilation): footage. Originals, proxies, excerpts, pieces, analysis and the
rest named by what they hold are read from prod's bucket by the dev relay
whenever dev's hasn't got them (apps/relay/src/live_footage.ts), read only.

Prod is only read: queries and GETs on the live relay, nothing else. Since
Dec 6 both relays answer from D1 (Convex is frozen), so nothing here asks
Convex. Dev's project names whoever ran this as who started it (the relay
takes that from the sign-in).
"""
import hashlib
import json
import os
import re
import sys
import time
from pathlib import Path

import httpx

PROD = "https://edit-relay.sphe-g-personal.workers.dev"
DEV = "https://edit-relay-dev.sphe-g-personal.workers.dev"
ACCOUNTS = "https://accounts.spheceo.com"
HOLDER = "copy-to-dev"
# The dev relay reads these from prod's bucket (live_footage.ts READ_THROUGH): never copied.
READ_THROUGH = ("edit/originals/", "edit/proxies/", "edit/excerpts/", "edit/pieces/", "edit/analysis/", "edit/cleaned/",
                "edit/scrub/", "edit/sound/", "edit/library/", "edit/render-chunks/")
# Prod's finished videos and shares (dev makes its own), and bodies (copied as the project's own, above).
NOT_COPIED = ("edit/exports/", "edit/reviews/", "edit/projects/")
# A project file bigger than this is left out (said so): they're its notes and research, never footage.
MAX_FILE = 512 * 1024 * 1024


# --- The sign-in: an Edit home's, as crates/edit-server's accounts.rs and keychain.rs keep and renew it ---------------

def sign_in(home: Path) -> str:
    """A fresh access token for the person signed in to `home`, its rotated refresh token kept before it's used."""
    where = home / "sign-in.where"
    store = Path(where.read_text().strip()) if where.exists() and where.read_text().strip() else home / "sign-in.json"
    if not store.exists():
        raise SystemExit(f"nobody is signed in to {home} here (no {store.name}): sign in to a dev Edit (`just dev`) first")
    account = "home-" + hashlib.sha256(str(home).encode()).hexdigest()[:16]
    tag = f"{os.getpid()}:{int(time.time() * 1000)}:{os.urandom(6).hex()}"
    held = take_lock(home, tag)
    try:
        refresh = json.loads(store.read_text()).get(account)
        if not isinstance(refresh, str):
            raise SystemExit(f"nobody is signed in to {home}: sign in to a dev Edit (`just dev`) first")
        answer = httpx.post(f"{ACCOUNTS}/app/token", json={"grant_type": "refresh_token", "refresh_token": refresh, "client_id": "edit"},
                            headers={"accept": "application/json", "user-agent": "Edit copy-to-dev"}, timeout=30)
        value = answer.json() if answer.headers.get("content-type", "").startswith("application/json") else {}
        if answer.status_code != 200 or not isinstance(value.get("access_token"), str) or not isinstance(value.get("refresh_token"), str):
            raise SystemExit(f"renewing {home}'s sign-in: {answer.status_code} {value.get('error_description') or value.get('error') or ''}".strip())
        values = json.loads(store.read_text())
        values[account] = value["refresh_token"]
        write_private(store, json.dumps(values).encode())
        return value["access_token"]
    finally:
        if held:
            release_lock(home, tag)


def take_lock(home: Path, tag: str) -> bool:
    """`<home>/.sign-in.lock`, as Edit takes it (a dead or 30 s old holder's broken), waiting at most 20 s."""
    path = home / ".sign-in.lock"
    deadline = time.time() + 20
    while True:
        try:
            fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            with os.fdopen(fd, "w") as out:
                out.write(json.dumps({"pid": os.getpid(), "at": int(time.time() * 1000), "tag": tag}))
            return True
        except FileExistsError:
            try:
                mark = json.loads(path.read_text())
            except (OSError, ValueError):
                mark = {}
            age = time.time() * 1000 - mark.get("at", 0) if isinstance(mark.get("at"), int) else float("inf")
            if age > 30_000 or not alive(mark.get("pid")):
                path.unlink(missing_ok=True)
                continue
            if time.time() > deadline:
                return False
            time.sleep(0.15)
        except OSError:
            return False


def alive(pid) -> bool:
    if not isinstance(pid, int) or pid <= 0:
        return False
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True


def release_lock(home: Path, tag: str) -> None:
    path = home / ".sign-in.lock"
    try:
        if json.loads(path.read_text()).get("tag") == tag:
            path.unlink()
    except (OSError, ValueError):
        pass


def write_private(path: Path, data: bytes) -> None:
    """Written beside and renamed over, readable only by this user (a rotated token half written signs the person out)."""
    beside = path.with_name(f"{path.name}.{os.getpid()}.next")
    fd = os.open(beside, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "wb") as out:
        out.write(data)
    os.chmod(beside, 0o600)
    os.replace(beside, path)


# --- The relays -------------------------------------------------------------------------------------------------------

class Relay:
    def __init__(self, base: str, token: str, read_only: bool):
        self.base, self.read_only = base, read_only
        self.http = httpx.Client(headers={"authorization": f"Bearer {token}"}, timeout=120)

    def post(self, route: str, body: dict) -> dict:
        answer = self.http.post(f"{self.base}/v1/cloud/{route}", json=body)
        if answer.status_code != 200:
            raise RuntimeError(f"{self.base} {route}: {answer.status_code} {answer.text[:300]}")
        return answer.json()

    def call(self, kind: str, path: str, **args):
        # Prod is only read.
        if self.read_only and kind != "query":
            raise RuntimeError(f"refused: {kind} {path} on prod")
        answer = self.post("convex", {"kind": kind, "path": path, "args": args})
        if answer.get("status") != "success":
            raise RuntimeError(f"{path}: {answer.get('errorMessage', answer)}")
        return answer["value"]

    def url(self, key: str, method: str) -> str:
        if self.read_only and method != "GET":
            raise RuntimeError(f"refused: {method} {key} on prod")
        return self.post("r2/url", {"key": key, "method": method})["url"]

    def size(self, key: str):
        head = self.post("r2/head", {"key": key})
        return head.get("size") if head.get("exists") else None

    def listed(self, prefix: str):
        cursor = None
        while True:
            page = self.post("r2/list", {"prefix": prefix, **({"cursor": cursor} if cursor else {})})
            yield from page.get("objects", [])
            cursor = page.get("cursor")
            if not cursor:
                return


def main():
    argv = sys.argv[1:]
    home = Path(os.path.expanduser(argv[argv.index("--home") + 1])) if "--home" in argv else Path.home() / ".edit-dev"
    skip = {argv.index("--home") + 1} if "--home" in argv else set()
    args = [arg for at, arg in enumerate(argv) if not arg.startswith("--") and at not in skip]
    dry = "--dry-run" in argv
    token = sign_in(home)
    prod, dev = Relay(PROD, token, read_only=True), Relay(DEV, token, read_only=False)
    projects = prod.call("query", "edit:listProjects")
    if "--list" in argv or not args:
        for one in projects:
            print(f"{one['projectId']}  {one['name']}")
        return
    wanted = args[0]
    matches = [one for one in projects if one["projectId"] == wanted] or \
              [one for one in projects if wanted.lower() in one["name"].lower()]
    if len(matches) != 1:
        raise SystemExit(f"{len(matches)} prod projects match {wanted!r}: " + ", ".join(one["name"] for one in matches[:8]))
    card = matches[0]
    project_id = card["projectId"]
    found = prod.call("query", "edit:getProject", projectId=project_id)
    body = httpx.get(found["bodyUrl"], timeout=600).raise_for_status().content
    text = body.decode()
    sources = sorted(set(re.findall(r'"((?:drive|sha256|youtube):[^"]+)"', text)))
    rows = []
    for at in range(0, len(sources), 100):
        rows += prod.call("query", "edit:listMedia", sources=sources[at:at + 100])
    named = set(re.findall(r'"(edit/[^"]+)"', text + json.dumps(found.get("summary"))))
    keys = sorted(key for key in named if ".." not in key and not key.startswith(READ_THROUGH + NOT_COPIED))
    research = f"edit/research/projects/{project_id}/"
    try:
        keys += sorted({one["key"] for one in prod.listed(research)} - set(keys))
    except RuntimeError as error:
        print(f"  its research isn't listed ({error}): left out")
    print(f"{card['name']} ({project_id}): {len(sources)} sources, {len(rows)} registered (their footage read from prod), "
          f"{len(keys)} project files")
    if dry:
        for key in keys:
            print(f"  would copy {key}")
        return

    # Open in a dev Edit: copying again replaces the body under it and takes its lock, and its own changes come
    # back as a conflict (Killer Pastor, Nov 8). Close it there first, or --force.
    held = (dev.call("query", "edit:getProject", projectId=project_id) or {}).get("lock")
    if held and held.get("holder") != HOLDER and "--force" not in argv:
        sys.exit(f"{card['name']} is open in a dev Edit ({held.get('holder')}): close it there first, or pass --force to replace it anyway")
    lock = dev.call("mutation", "edit:acquireLock", projectId=project_id, holder=HOLDER, force=True)
    dev.call("mutation", "edit:deleteProject", projectId=project_id, lockToken=lock["token"])
    lock = dev.call("mutation", "edit:acquireLock", projectId=project_id, holder=HOLDER, force=True)
    upload = dev.call("mutation", "edit:uploadUrl")
    stored = httpx.post(upload, content=body, headers={"content-type": "application/json"}, timeout=600).raise_for_status().json()["storageId"]
    dev.call("mutation", "edit:commitProject", projectId=project_id, baseRev=0, storageId=stored, name=card["name"],
             summary=found.get("summary"), holder=HOLDER, lockToken=lock["token"])
    dev.call("mutation", "edit:releaseLock", projectId=project_id, lockToken=lock["token"])
    print(f"D1: the project's body is in dev; open it in `just dev`")

    for row in rows:
        fields = {name: row[name] for name in ("name", "originalKey", "originalReady", "proxyKey", "proxyReady", "size", "duration")
                  if row.get(name) is not None}
        dev.call("mutation", "edit:putMedia", source=row["source"], **fields)
    print(f"D1: {len(rows)} footage rows in dev")

    copied = skipped = missing = 0
    for key in keys:
        size = prod.size(key)
        if size is None:
            missing += 1
            continue
        if size > MAX_FILE:
            print(f"  left out {key} ({size / 1e9:.1f} GB)")
            continue
        try:
            if dev.size(key) == size:
                skipped += 1
                continue
            data = httpx.get(prod.url(key, "GET"), timeout=600).raise_for_status().content
            httpx.put(dev.url(key, "PUT"), content=data, timeout=600).raise_for_status()
        except (RuntimeError, httpx.HTTPError) as error:
            print(f"  not copied {key}: {error}")
            continue
        copied += 1
        print(f"  copied {key} ({size / 1e6:.1f} MB)", flush=True)
    print(f"R2: {copied} project files copied, {skipped} already in dev, {missing} not in prod")


if __name__ == "__main__":
    main()
