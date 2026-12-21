"""Adapted for Drawbar's PR-specific HeyDeer checks and status workflow.

Inspan
Copyright 2026 Paul Otto
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import time
from typing import Any

Record = dict[str, Any]
Result = tuple[str, str]
BOTS = {
    "coderabbitai[bot]": "CodeRabbit",
    "heydeer[bot]": "HeyDeer",
    "chatgpt-codex-connector[bot]": "Codex",
    "copilot-pull-request-reviewer[bot]": "Copilot",
}
CHECKS = {
    ("heydeer", "HeyDeer Review"): "HeyDeer",
    ("coderabbitai", "CodeRabbit"): "CodeRabbit",
}
HINTS = {
    "coderabbit": "@coderabbitai review",
    "heydeer": "@heydeer review",
    "codex": "@codex review",
    "copilot": "request Copilot review",
}
LIMIT = re.compile(
    r"not enough credits|out of credits|insufficient credits|credit limit|usage limit|"
    r"quota (?:exceeded|exhausted)|rate[- ]?limit(?:ed| exceeded| reached| hit)|too many requests|throttled",
    re.IGNORECASE,
)
COPILOT_UNABLE = re.compile(
    r"copilot (?:encountered an error and )?(?:was unable|wasn['\u2019]t able) to review (?:this pull request|any files)\b"
)
COPILOT_LIMIT_NOTICE = re.compile(
    r"(?:(?:usage|credit|rate)[- ]limit (?:reached|exceeded|hit)|quota (?:exceeded|exhausted)|"
    r"too many requests|(?:not enough|out of|insufficient) credits|rate[- ]limited|throttled|"
    r"you(?:'ve| have)? (?:reached|exceeded) your (?:copilot )?(?:usage limit|rate limit|credit limit|quota))",
)


def api(path: str, *args: str) -> Any:
    endpoint = f"repos/{os.environ['REPO']}/{path}"
    command = ["gh", "api", endpoint, *args]
    try:
        return json.loads(subprocess.check_output(command))
    except subprocess.CalledProcessError:
        if path.startswith("collaborators/"):
            raise
        time.sleep(2)
        return json.loads(subprocess.check_output(command))


def pages(path: str, key: str = "") -> list[Record]:
    sep = "&" if "?" in path else "?"
    data = api(f"{path}{sep}per_page=100", "--paginate", "--slurp")
    return [row for page in data for row in (page[key] if key else page)]


def writer(user: Record) -> bool:
    login = user.get("login")
    if not login or user.get("type") != "User" or login.endswith("[bot]"):
        return False
    try:
        permission = api(f"collaborators/{login}/permission")["permission"]
    except subprocess.CalledProcessError:
        print(f"Could not verify write access for @{login}", file=sys.stderr)
        return False
    return permission in {"write", "maintain", "admin"}


def provenance(pr: Record) -> str:
    if (pr["head"]["repo"] or {}).get("full_name") != os.environ["REPO"]:
        return ""
    fence = ""
    for line in (pr.get("body") or "").splitlines():
        if fence:
            if re.fullmatch(r" {0,3}" + fence + fence[0] + r"*\s*", line):
                fence = ""
        elif match := re.match(r" {0,3}(`{3,}|~{3,})", line):
            fence = match[1]
        elif match := re.match(r"Reviewed with review-loop: ([1-9][0-9]*) rounds? with \S", line):
            first_party = pr["user"]["login"] == "ottoops-agents[bot]" or writer(pr["user"])
            return match[1] if first_party else ""
    return ""


def copilot_comment_state(body: str) -> str:
    opening = re.split(r"[.!?\n]", body.strip(), maxsplit=1)[0].strip().lower()
    if COPILOT_UNABLE.match(opening):
        limited = re.search(r"\bquota\b", opening) or LIMIT.search(opening)
        return "THROTTLED" if limited else "PENDING"
    return "THROTTLED" if COPILOT_LIMIT_NOTICE.fullmatch(opening) else "COMMENTED"


def review_states(head: str, reviews: list[Record]) -> dict[str, str]:
    states = {}
    for review in reviews:
        bot = BOTS.get((review.get("user") or {}).get("login", ""))
        if not bot or review["commit_id"] != head:
            continue
        state = review["state"]
        if state in {"APPROVED", "CHANGES_REQUESTED", "DISMISSED"}:
            states[bot] = state
        elif state == "COMMENTED" and states.get(bot) != "CHANGES_REQUESTED":
            if bot == "Copilot" and states.get(bot) not in {"APPROVED", "COMMENTED"}:
                states[bot] = copilot_comment_state(review.get("body") or "")
            elif bot == "HeyDeer":
                states[bot] = state
    return states


def check_states(head: str, runs: list[Record]) -> dict[str, str]:
    states = {}
    for run in sorted(runs, key=lambda r: r["id"]):
        slug = (run.get("app") or {}).get("slug") or ""
        bot = CHECKS.get((slug.lower(), run["name"]))
        if not bot or run["head_sha"] != head:
            continue
        result = run.get("conclusion") if run["status"] == "completed" else None
        output = run.get("output") or {}
        if result in {"skipped", "neutral", "cancelled"} and LIMIT.search(
            f"{output.get('title')} {output.get('summary')}"
        ):
            result = "throttled"
        states[bot] = result or "pending"
    return states


def comment_states(head: str, comments: list[Record], since: str) -> dict[str, str]:
    states = {}
    for comment in sorted(comments, key=lambda c: c["updated_at"]):
        bot = BOTS.get((comment.get("user") or {}).get("login", ""))
        if bot not in {"Codex", "CodeRabbit"}:
            continue
        body = comment.get("body") or ""
        marker = re.search(r"<!-- codex-review-state:v1 (\{.*\}) -->", body)
        if bot == "Codex" and marker:
            try:
                data = json.loads(marker[1])
            except json.JSONDecodeError:
                continue
            review = data.get("code_review") if isinstance(data, dict) else None
            if not isinstance(review, dict) or review.get("commit_sha") != head:
                continue
            status = review.get("status")
            if status == "completed":
                states[bot] = "success"
            elif status in ("failed", "error", "errored", "cancelled", "canceled", "skipped"):
                states[bot] = "throttled" if LIMIT.search(body) else "failure"
            else:
                states[bot] = "pending"
        elif comment["created_at"] >= since and states.get(bot) not in {"success", "failure"}:
            states[bot] = "throttled" if LIMIT.search(body) else "pending"
    return states


def verdict(
    pr: Record, configured: str, reviews: list[Record], runs: list[Record], comments: list[Record], since: str
) -> Result:
    head = pr["head"]["sha"]
    short = head[:7]
    states = review_states(head, reviews)
    checks = check_states(head, runs)
    notices = comment_states(head, comments, since)
    for bot, state in states.items():
        if state == "CHANGES_REQUESTED":
            return "failure", f"{bot} requested changes on {short}"
    for bot, outcome in [*checks.items(), *notices.items()]:
        if outcome in {"failure", "timed_out", "action_required", "startup_failure", "stale"}:
            return "failure", f"{bot} review {outcome} on {short}"
    for bot, state in states.items():
        if bot == "HeyDeer" and checks.get(bot) != "success":
            continue
        if state in {"APPROVED", "COMMENTED"}:
            return "success", f"{bot} reviewed {short}"
    if notices.get("Codex") == "success":
        return "success", f"Codex reviewed {short}"

    chain = list(dict.fromkeys(name.strip().lower() for name in configured.split(",") if name.strip()))
    if not chain or any(name not in HINTS for name in chain):
        return "failure", "Invalid AI_REVIEWER, use coderabbit, heydeer, codex or copilot"
    limited = {
        bot.lower()
        for bot, state in [*checks.items(), *notices.items(), *states.items()]
        if state.lower() == "throttled"
    }
    waiting = next((name for name in chain if name not in limited), None)
    names = ",".join(name for name in chain if name in limited)
    if waiting:
        prefix = f"{names} credit/rate-limited, try" if names else "Waiting for"
        return "pending", f"{prefix} {waiting} on {short} ({HINTS[waiting]})"
    reason = f"{names} credit/rate-limited on {short}"
    if rounds := provenance(pr):
        return "success", f"{reason}, passed via review-loop ({rounds} rounds)"
    return "pending", f"{reason}, needs review-loop provenance or maintainer skip"


def evaluate(pr: Record, configured: str) -> Result:
    number = pr["number"]
    head = pr["head"]["sha"]
    return verdict(
        pr,
        configured,
        pages(f"pulls/{number}/reviews"),
        pages(f"commits/{head}/check-runs?filter=latest", "check_runs"),
        pages(f"issues/{number}/comments"),
        api(f"commits/{head}")["commit"]["committer"]["date"],
    )


if __name__ == "__main__":
    print(*evaluate(json.load(sys.stdin), os.environ["REVIEWER"]), sep="\t")
