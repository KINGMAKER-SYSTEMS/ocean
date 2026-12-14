#!/usr/bin/env python3
"""Print the next stable patch tag for a releasable main snapshot."""

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

STABLE_TAG = re.compile(r"v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")
REQUIRED_JOBS = {"Build scope", "Build Ocean", "Build Surface"}


def latest_stable_tag(tags):
    versions = (STABLE_TAG.fullmatch(tag) for tag in tags)
    return max(
        (tuple(map(int, match.groups())) for match in versions if match),
        default=None,
    )


def git(*args):
    return subprocess.check_output(["git", *args])


def docs_only(base, head):
    # Inspect each commit, including merge resolutions. A later revert must
    # not hide an earlier code change, and renames must check both paths.
    paths = git(
        "log", "--format=", "--name-only", "--no-renames",
        "--diff-merges=first-parent", "-z", f"{base}..{head}",
    )
    return all(
        path.endswith(b".md") or path.startswith((b"events/", b"docs/"))
        for path in paths.split(b"\0")
        if path
    )


def patch_candidate(head):
    version = latest_stable_tag(git("tag", "--list").decode().splitlines())
    if version is None:
        return None, "no stable release tag"
    major, minor, patch = version
    base = git("rev-parse", f"refs/tags/v{major}.{minor}.{patch}^{{commit}}").decode().strip()
    if base == head:
        return None, "main is already tagged"
    if subprocess.run(["git", "merge-base", "--is-ancestor", base, head]).returncode:
        return None, "latest stable tag is outside main history"
    if docs_only(base, head):
        return None, "only documentation changed since the latest stable tag"
    return f"v{major}.{minor}.{patch + 1}", None


def main_head_green(head, run, jobs):
    return (
        run.get("head_sha") == head
        and run.get("status") == "completed"
        and run.get("conclusion") == "success"
        and REQUIRED_JOBS <= {job.get("name") for job in jobs}
        and all(
            job.get("status") == "completed"
            and (
                job.get("conclusion") == "success"
                or (
                    job.get("name") in {"Build Ocean", "Build Surface"}
                    and job.get("conclusion") == "skipped"
                )
            )
            for job in jobs
        )
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("head", help="exact main commit to inspect")
    parser.add_argument("run", type=Path, help="latest main push CI run JSON")
    parser.add_argument("jobs", type=Path, help="CI run attempt jobs as a JSON array")
    args = parser.parse_args()
    tag, reason = patch_candidate(args.head)
    if tag and not main_head_green(
        args.head, json.loads(args.run.read_text()), json.loads(args.jobs.read_text())
    ):
        reason = "main push CI is missing, pending, or failed"
    if reason:
        print(f"Skipping release: {reason}", file=sys.stderr)
    else:
        print(tag)


if __name__ == "__main__":
    main()
