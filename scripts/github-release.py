#!/usr/bin/env python3
"""Copy a release from Forgejo to the GitHub mirror, files and all.

    github-release.py <tag>...

Forgejo's push mirror carries commits and tags to GitHub and nothing else, so
a release there has to be made. This reads the release as Forgejo publishes
it (its title, notes, whether it is a pre-release, and every file) and makes
the same one on GitHub. Running it again finishes what an earlier run left:
a release that exists is kept, and a file already there at the right size is
left alone.

The tag has to be on GitHub already, which is the mirror's job. A release is
never made for a tag GitHub doesn't have: GitHub would invent the tag on its
default branch, pointing at the wrong commit.

Reads MIRROR_GITHUB_TOKEN, a GitHub token that may write the mirror's
contents (Forgejo refuses a secret whose name starts with GITHUB_). Without
it nothing is done, and that isn't a failure: a fork has no mirror.
FORGEJO_RELEASES is where to read from (the API URL of the repository) and
MIRROR_GITHUB_REPO where to write, when they aren't the usual two.
"""

import json
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

FORGEJO = os.environ.get("FORGEJO_RELEASES") or "https://code.squarecows.com/api/v1/repos/ric/omnimem"
REPO = os.environ.get("MIRROR_GITHUB_REPO") or "richarvey/OmniMem"
API = f"https://api.github.com/repos/{REPO}"
UPLOADS = f"https://uploads.github.com/repos/{REPO}"
# How long to wait for the mirror to bring a tag across: it pushes when
# Forgejo gets a commit, and a release is published an hour or so after its
# tag, so this is only for a mirror that is running late.
TAG_WAIT = 10 * 60


def call(url, token=None, method="GET", data=None, content_type=None, accept="application/json"):
    """One request. Answers (status, body): an HTTP error is an answer too."""
    request = urllib.request.Request(url, data=data, method=method)
    request.add_header("Accept", accept)
    request.add_header("User-Agent", "omnimem-release-mirror")
    if token:
        request.add_header("Authorization", f"Bearer {token}")
        request.add_header("X-GitHub-Api-Version", "2022-11-28")
    if content_type:
        request.add_header("Content-Type", content_type)
    try:
        with urllib.request.urlopen(request, timeout=600) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.read()


def parsed(body):
    """A body as JSON, or None when it isn't (a gateway's 502 page, say)."""
    if not body:
        return None
    try:
        return json.loads(body)
    except ValueError:
        return None


def github(token, method, url, payload=None):
    data = json.dumps(payload).encode() if payload is not None else None
    status, body = call(url, token, method, data, "application/json" if data else None, "application/vnd.github+json")
    return status, parsed(body)


def said(answer):
    """GitHub's reason for a refusal, which is never anything we sent."""
    return answer.get("message", "no reason given") if isinstance(answer, dict) else "no reason given"


def wait_for_tag(token, tag):
    deadline = time.monotonic() + TAG_WAIT
    quoted = urllib.parse.quote(tag, safe="")
    while True:
        status, answer = github(token, "GET", f"{API}/git/ref/tags/{quoted}")
        if status == 200:
            return
        if status != 404:
            sys.exit(f"GitHub wouldn't say whether it has the tag {tag}: {status} {said(answer)}")
        if time.monotonic() >= deadline:
            sys.exit(
                f"GitHub has no tag {tag}, so no release was made there. The push mirror brings tags "
                "across: look at its last error in the repository's settings on Forgejo, then run this again."
            )
        print(f"GitHub has no tag {tag} yet: waiting for the mirror", flush=True)
        time.sleep(30)


def mirror(token, tag):
    quoted = urllib.parse.quote(tag, safe="")
    status, body = call(f"{FORGEJO}/releases/tags/{quoted}")
    if status != 200:
        sys.exit(f"Forgejo has no release for {tag} ({status})")
    source = parsed(body)
    if not isinstance(source, dict):
        sys.exit(f"Forgejo's answer for the {tag} release wasn't JSON")

    wait_for_tag(token, tag)

    status, release = github(token, "GET", f"{API}/releases/tags/{quoted}")
    if status == 404:
        status, release = github(token, "POST", f"{API}/releases", {
            "tag_name": tag,
            "name": source["name"],
            "body": source["body"],
            "prerelease": bool(source["prerelease"]),
            # Never GitHub's "latest" by the accident of being made last: a
            # 7.0 fix published after 7.1 is not the latest OmniMem.
            "make_latest": "legacy",
        })
        if status != 201:
            sys.exit(f"GitHub wouldn't make the release {tag}: {status} {said(release)}")
        print(f"Made {tag} on GitHub", flush=True)
    elif status != 200:
        sys.exit(f"GitHub wouldn't show the release {tag}: {status} {said(release)}")

    if not isinstance(release, dict):
        sys.exit(f"GitHub's answer for the release {tag} wasn't JSON")
    there = {asset["name"]: asset for asset in release.get("assets", [])}
    for asset in sorted(source["assets"], key=lambda a: a["name"]):
        name, size = asset["name"], asset["size"]
        have = there.get(name)
        if have and have["size"] == size and have["state"] == "uploaded":
            continue
        if have:
            # Half an upload, or a file that has changed since.
            status, answer = github(token, "DELETE", f"{API}/releases/assets/{have['id']}")
            if status != 204:
                sys.exit(f"GitHub wouldn't replace {name} on {tag}: {status} {said(answer)}")
        status, data = call(asset["browser_download_url"], accept="application/octet-stream")
        if status != 200 or len(data) != size:
            sys.exit(f"Couldn't read {name} from Forgejo's {tag} release ({status}, {len(data)} of {size} bytes)")
        url = f"{UPLOADS}/releases/{release['id']}/assets?name={urllib.parse.quote(name, safe='')}"
        status, body = call(url, token, "POST", data, "application/octet-stream", "application/vnd.github+json")
        if status != 201:
            sys.exit(f"GitHub wouldn't take {name} for {tag}: {status} {said(parsed(body))}")
        print(f"Attached {name} to {tag}", flush=True)
    print(f"https://github.com/{REPO}/releases/tag/{tag}", flush=True)


def main():
    tags = sys.argv[1:]
    if not tags or any(tag.startswith("-") for tag in tags):
        sys.exit(f"usage: {sys.argv[0]} <tag>...")
    token = os.environ.get("MIRROR_GITHUB_TOKEN", "").strip()
    if not token:
        print("MIRROR_GITHUB_TOKEN isn't set, so nothing was copied to GitHub.")
        return
    for tag in tags:
        mirror(token, tag)


if __name__ == "__main__":
    main()
