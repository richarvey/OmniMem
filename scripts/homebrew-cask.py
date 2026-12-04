#!/usr/bin/env python3
"""Point the Homebrew cask at a release's DMG.

    homebrew-cask.py <tag>            # write Casks/omnimem.rb in the tap
    homebrew-cask.py --print <tag>    # only print the cask

The cask is one file in a tap, a repository of its own on GitHub
(HOMEBREW_TAP_REPO), and `brew upgrade` follows whatever version that file
names. So a release ends by rewriting it: the version, and the DMG's SHA-256
as the release on GitHub publishes it, which is where the cask downloads from.
That release is scripts/github-release.py's work, so this runs after it.

A pre-release never reaches the cask, and neither does a version older than
the one it already names: a 7.1 fix published after 7.2 is not what
`brew upgrade` should bring.

Reads MIRROR_GITHUB_TOKEN, which must also be allowed to write the tap's
contents. Without it nothing is done, and that isn't a failure: a fork has no
tap.
"""

import base64
import json
import os
import re
import sys
import urllib.error
import urllib.request

REPO = os.environ.get("MIRROR_GITHUB_REPO") or "richarvey/OmniMem"
TAP = os.environ.get("HOMEBREW_TAP_REPO") or "richarvey/homebrew-tap"
PATH = "Casks/omnimem.rb"

# The data folder is left out of `zap` on purpose: it holds the memories, and
# nothing brew does should be able to delete those.
CASK = '''cask "omnimem" do
  version "{version}"
  sha256 "{sha256}"

  url "https://github.com/{repo}/releases/download/v#{{version}}/OmniMem-#{{version}}-arm64.dmg",
      verified: "github.com/{repo}/"
  name "OmniMem"
  desc "Self-hosted semantic memory for AI agents, served over MCP"
  homepage "https://omnimem.org/"

  livecheck do
    url :url
    strategy :github_latest
  end

  depends_on arch: :arm64
  depends_on macos: ">= :ventura"

  app "OmniMem.app"
  binary "#{{appdir}}/OmniMem.app/Contents/MacOS/omnimem"

  uninstall quit: "com.squarecows.OmniMem"

  caveats <<~EOS
    OmniMem lives in the menu bar. Your memories are kept in
      ~/Library/Application Support/com.squarecows.OmniMem
    and uninstalling the cask leaves them there.
  EOS
end
'''


def call(url, token=None, method="GET", payload=None, accept="application/vnd.github+json"):
    """One request. Answers (status, body): an HTTP error is an answer too."""
    data = json.dumps(payload).encode() if payload is not None else None
    request = urllib.request.Request(url, data=data, method=method)
    request.add_header("Accept", accept)
    request.add_header("User-Agent", "omnimem-homebrew-cask")
    if token:
        request.add_header("Authorization", f"Bearer {token}")
        request.add_header("X-GitHub-Api-Version", "2022-11-28")
    if data:
        request.add_header("Content-Type", "application/json")
    try:
        with urllib.request.urlopen(request, timeout=120) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.read()


def said(body):
    """GitHub's reason for a refusal, which is never anything we sent."""
    try:
        return json.loads(body).get("message", "no reason given")
    except (ValueError, AttributeError):
        return "no reason given"


def numbers(version):
    return tuple(int(part) for part in version.split("."))


def cask_for(version):
    """The cask for a version, with the SHA-256 its release on GitHub gives."""
    dmg = f"OmniMem-{version}-arm64.dmg"
    url = f"https://github.com/{REPO}/releases/download/v{version}/{dmg}.sha256"
    status, body = call(url, accept="application/octet-stream")
    if status != 200:
        sys.exit(f"GitHub's v{version} release has no {dmg}.sha256 ({status}), so the cask was left alone")
    words = body.decode("ascii", "replace").split()
    if not words or not re.fullmatch(r"[0-9a-f]{64}", words[0]):
        sys.exit(f"{dmg}.sha256 on GitHub isn't a SHA-256, so the cask was left alone")
    return CASK.format(version=version, sha256=words[0], repo=REPO)


def main():
    args = sys.argv[1:]
    only_print = args[:1] == ["--print"]
    if only_print:
        args = args[1:]
    if len(args) != 1 or not re.fullmatch(r"v\d+\.\d+\.\d+(-.+)?", args[0]):
        sys.exit(f"usage: {sys.argv[0]} [--print] v<version>")
    version = args[0][1:]
    if "-" in version:
        print(f"{version} is a pre-release, so the cask was left alone.")
        return
    if only_print:
        print(cask_for(version), end="")
        return
    token = os.environ.get("MIRROR_GITHUB_TOKEN", "").strip()
    if not token:
        print("MIRROR_GITHUB_TOKEN isn't set, so the cask was left alone.")
        return

    api = f"https://api.github.com/repos/{TAP}/contents/{PATH}"
    status, body = call(api, token)
    if status == 200:
        try:
            there = json.loads(body)
        except ValueError:
            sys.exit("GitHub's answer for the cask wasn't JSON: try again")
        current = base64.b64decode(there["content"]).decode()
        named = re.search(r'^\s*version "(\d+\.\d+\.\d+)"', current, re.M)
        if named and numbers(named.group(1)) > numbers(version):
            print(f"The cask is already at {named.group(1)}, newer than {version}: left alone.")
            return
    elif status == 404:
        there, current = None, None
    else:
        sys.exit(f"GitHub wouldn't show the cask in {TAP}: {status} {said(body)}")

    cask = cask_for(version)
    if cask == current:
        print(f"The cask is already at {version}.")
        return
    payload = {"message": f"omnimem {version}", "content": base64.b64encode(cask.encode()).decode()}
    if there:
        payload["sha"] = there["sha"]
    status, body = call(api, token, "PUT", payload)
    if status not in (200, 201):
        sys.exit(f"GitHub wouldn't take the cask in {TAP}: {status} {said(body)}")
    print(f"The cask is at {version}: https://github.com/{TAP}/blob/HEAD/{PATH}")


if __name__ == "__main__":
    main()
