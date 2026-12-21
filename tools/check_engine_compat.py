#!/usr/bin/env python3
"""ruby#421 -- verify ENGINE-COMPAT.json against the live registries.

The manifest maps one engine commit to the package versions that carry
it across the four registries. This check keeps it honest: every field
must match what the registry actually serves, and the crates version's
release tag must point at the manifest's engine commit. A train that
rides without updating the manifest fails here.

    python3 tools/check_engine_compat.py
"""
import json
import os
import sys
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
MANIFEST = json.load(open(os.path.join(ROOT, "ENGINE-COMPAT.json")))


def get(url):
    # api.github.com is anonymous-rate-limited per IP, and hosted
    # runners share IPs: the tag lookup died with HTTP 403 on the
    # 1.5.39 train's main run. Authenticate when CI provides a token.
    headers = {"User-Agent": "parsanol-compat-check"}
    token = os.environ.get("GITHUB_TOKEN")
    if token and url.startswith("https://api.github.com/"):
        headers["Authorization"] = f"Bearer {token}"
    request = urllib.request.Request(url, headers=headers)
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.load(response)


failures = []


def expect(name, actual, wanted):
    if actual != wanted:
        failures.append(f"{name}: registry serves {actual!r}, manifest says {wanted!r}")


def expect_in(name, wanted, versions):
    if wanted not in versions:
        failures.append(f"{name}: registry does not serve {wanted!r}")


# crates.io: the manifest's crates version is the max published
crate = get("https://crates.io/api/v1/crates/parsanol")["crate"]["max_version"]
expect("crates", crate, MANIFEST["crates"])

# the release tag for that version points at the engine commit
tag = get("https://api.github.com/repos/parsanol/parsanol-rs/git/ref/tags/"
          f"parsanol-v{MANIFEST['crates']}")["object"]
commit = tag["sha"]
if tag["type"] == "tag":
    # annotated tag: the ref names the tag object, not the commit
    commit = get(f"https://api.github.com/repos/parsanol/parsanol-rs/git/tags/{commit}")["object"]["sha"]
if commit != MANIFEST["engine_commit"]:
    failures.append(f"tag parsanol-v{MANIFEST['crates']}: points at {commit[:12]}, "
                    f"manifest says {MANIFEST['engine_commit'][:12]}")

# Every runtime version IS the engine version plus a one-character
# runtime revision, the engine being the crates version. A manifest
# that claims any other shape never passes, whatever the registries
# serve.
#   - RubyGems and PyPI carry it literally: engine 1.6.0 -> 1.6.0.0;
#     a runtime-only fix -> 1.6.0.1.
#   - npm takes three numeric segments only, so the revision folds into
#     the patch digit: engine 1.6.0 -> 1.6.0; a runtime-only fix ->
#     1.6.1; engine 1.6.1 -> 1.6.10.
RUNTIMES = ("wasm", "npm", "rubygems", "pypi")
engine_major, engine_minor, engine_patch = MANIFEST["crates"].split(".")
for runtime in RUNTIMES:
    version = MANIFEST[runtime]
    if runtime in ("rubygems", "pypi"):
        base, _, revision = version.rpartition(".")
        if len(revision) != 1 or not revision.isdigit() or base != MANIFEST["crates"]:
            failures.append(
                f"{runtime}: {version!r} is not the engine version + one runtime "
                f"revision character (expected {MANIFEST['crates']}.<one digit>)"
            )
    else:
        parts = version.split(".")
        if len(parts) != 3 or not all(part.isdigit() for part in parts):
            failures.append(f"{runtime}: {version!r} is not a three-segment npm version")
        elif (parts[0], parts[1], int(parts[2]) // 10) != (
            engine_major, engine_minor, int(engine_patch)
        ):
            failures.append(
                f"{runtime}: {version!r} is not the engine version with the runtime "
                f"revision folded into its patch digit (expected "
                f"{engine_major}.{engine_minor}.{int(engine_patch) * 10}.."
                f"{int(engine_patch) * 10 + 9})"
            )

# Each runtime's version EXISTS on its registry. A scheme change's
# legacy-line versions can sort ABOVE the new scheme forever (e.g.
# rubygems 1.3.151 > 1.6.0.0), so a max/latest comparison is wrong here:
# what the train guarantees is that the manifest's version is published.
# @parsanol/wasm was retired (parsanol-ts#166): since the 1.8.19 train the
# wasm tier ships inside the `parsanol` npm package (parsanol/browser), so
# the manifest's wasm entry is verified against that package's versions.
expect_in("wasm", MANIFEST["wasm"],
          list(get("https://registry.npmjs.org/parsanol")["versions"]))
expect_in("npm", MANIFEST["npm"],
          list(get("https://registry.npmjs.org/parsanol")["versions"]))
expect_in("rubygems", MANIFEST["rubygems"],
          [g["number"] for g in get("https://rubygems.org/api/v1/versions/parsanol.json")])
expect_in("pypi", MANIFEST["pypi"],
          list(get("https://pypi.org/pypi/parsanol/json")["releases"]))

if failures:
    print("\n".join(failures), file=sys.stderr)
    sys.exit(f"{len(failures)} engine-compat drift(s) -- update ENGINE-COMPAT.json with the train")
print("engine-compat: manifest matches all registries "
      f"({', '.join(f'{runtime} {MANIFEST[runtime]}' for runtime in RUNTIMES)}, "
      f"engine {MANIFEST['crates']})")
