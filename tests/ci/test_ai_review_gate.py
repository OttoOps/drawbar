from __future__ import annotations

import json
import os
import re
import stat
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path
from typing import Any

Record = dict[str, Any]
ROOT = Path(__file__).resolve().parents[2]
GATE_WORKFLOW = ROOT / ".github" / "workflows" / "ai-review-gate.yml"
RELAY_WORKFLOW = ROOT / ".github" / "workflows" / "ai-review-relay.yml"

SCRIPT = ROOT / ".github" / "scripts" / "ai_review.py"

SHA_A = "a" * 40
SHA_B = "b" * 40
SHA_C = "c" * 40
SHA_D = "d" * 40
SHA_E = "e" * 40

FAKE_GH = """\
#!{python}
import base64
import json
import os
import subprocess
import sys
from pathlib import Path


def parse_args(argv):
    if not argv or argv[0] != "api":
        sys.stderr.write(f"unexpected gh subcommand: {{argv!r}}\\n")
        sys.exit(2)
    method = "GET"
    paginate = False
    jq_expr = None
    fields = {{}}
    positional = []
    i = 1
    while i < len(argv):
        arg = argv[i]
        if arg == "--paginate":
            paginate = True
            i += 1
        elif arg in ("-X", "--method"):
            method = argv[i + 1]
            i += 2
        elif arg in ("-f", "--raw-field", "-F", "--field"):
            k, _, v = argv[i + 1].partition("=")
            fields[k] = v
            i += 2
        elif arg == "--jq":
            jq_expr = argv[i + 1]
            i += 2
        else:
            positional.append(arg)
            i += 1
    endpoint = positional[0] if positional else ""
    return method, endpoint, fields, paginate, jq_expr


def emit(payload, jq_expr):
    raw = json.dumps(payload)
    if jq_expr is None:
        sys.stdout.write(raw + "\\n")
        return
    proc = subprocess.run(
        ["jq", "-r", jq_expr],
        input=raw,
        text=True,
        capture_output=True,
        check=False,
    )
    sys.stderr.write(proc.stderr)
    if proc.returncode != 0:
        sys.exit(proc.returncode)
    sys.stdout.write(proc.stdout)


def main():
    fixture = json.loads(Path(os.environ["FAKE_GH_FIXTURE"]).read_text(encoding="utf-8"))
    method, endpoint, fields, paginate, jq_expr = parse_args(sys.argv[1:])

    log_path = Path(os.environ["FAKE_GH_LOG"])
    with log_path.open("a", encoding="utf-8") as f:
        f.write(json.dumps({{
            "method": method,
            "endpoint": endpoint,
            "fields": fields,
            "paginate": paginate,
        }}) + "\\n")

    if "/git/blobs/" in endpoint:
        data = Path(os.environ["FAKE_BLOB"]).read_bytes()
        if fixture.get("bad_blob"):
            data = b"raise SystemExit(123)"
        emit({{"content": base64.b64encode(data).decode()}}, jq_expr)
        return

    if method == "POST" and "/statuses/" in endpoint:
        sha = endpoint.rsplit("/", 1)[1]
        status = dict(fields, creator={{"login": "github-actions[bot]"}})
        fixture.setdefault("statuses", {{}}).setdefault(sha, []).insert(0, status)
        fixture.update(fixture.pop("after_post", {{}}))
        Path(os.environ["FAKE_GH_FIXTURE"]).write_text(json.dumps(fixture))
        emit({{"state": fields.get("state", ""), "description": fields.get("description", "")}}, jq_expr)
        return

    if endpoint == "graphql":
        number = str(fields.get("number", ""))
        pr_data = fixture.get("graphql", {{}}).get(number)
        if pr_data is None:
            sys.stderr.write(f"missing graphql fixture for PR #{{number}}\\n")
            sys.exit(1)
        emit(pr_data, jq_expr)
        return

    if "/actions/workflows/" in endpoint and endpoint.endswith("/runs"):
        page = str(fields.get("page", "1"))
        created = fields.get("created", "")
        windows = fixture.get("workflow_runs_windows")
        if windows is not None:
            pages = windows.get(created, {{}})
        else:
            pages = fixture.get("workflow_runs_pages", {{}})
        runs = pages.get(page, [])
        emit({{"workflow_runs": runs}}, jq_expr)
        return

    if endpoint.endswith("/pulls"):
        emit(fixture.get("open_pulls", []), jq_expr)
        return

    route = endpoint.split("?")[0]
    if "/collaborators/" in route:
        emit({{"permission": fixture.get("permission", "read")}}, jq_expr)
        return
    if route.endswith("/events"):
        emit(fixture.get("events", []), jq_expr)
        return
    if route.endswith(("/reviews", "/comments", "/check-runs")):
        if not paginate or "--slurp" not in sys.argv or "per_page=100" not in endpoint:
            sys.exit(2)
        if route.endswith("/reviews"):
            if fixture.get("reviews_error"):
                sys.exit(1)
            pr_num = route.split("/")[-2]
            pages = [fixture.get("reviews", {{}}).get(pr_num, [])] + fixture.get("more_reviews", [])
        elif route.endswith("/comments"):
            pages = [fixture.get("comments", [])]
        else:
            pages = [{{"check_runs": fixture.get("runs", [])}}]
        emit(pages, jq_expr)
        return
    if "/commits/" in route and not route.endswith("/statuses"):
        emit({{"commit": {{"committer": {{"date": "2026-12-21T12:00:00Z"}}}}}}, jq_expr)
        return

    if "/pulls/" in endpoint:
        pr_num = endpoint.split("/pulls/")[1].split("/")[0]
        pr_obj = fixture.get("pull_by_number", {{}}).get(pr_num)
        if pr_obj is None:
            sys.stderr.write(f"missing pull fixture for #{{pr_num}}\\n")
            sys.exit(1)
        emit(pr_obj, jq_expr)
        return

    if "/statuses" in endpoint:
        sha = endpoint.split("/commits/")[1].split("/")[0]
        emit(fixture.get("statuses", {{}}).get(sha, []), jq_expr)
        return

    sys.stderr.write(f"unhandled fake gh endpoint: {{method}} {{endpoint}} {{fields!r}}\\n")
    sys.exit(1)


if __name__ == "__main__":
    main()
"""


def extract_job_block(path: Path, job_name: str) -> list[str]:
    lines = path.read_text(encoding="utf-8").splitlines()
    jobs_idx = next(i for i, line in enumerate(lines) if line.strip() == "jobs:")
    job_prefix = f"  {job_name}:"
    start = next(i for i in range(jobs_idx + 1, len(lines)) if lines[i] == job_prefix)
    block = [lines[start]]
    for line in lines[start + 1 :]:
        if line.strip() and not line.startswith("    "):
            break
        block.append(line)
    return block


def extract_permissions(path: Path, job_name: str) -> dict[str, str]:
    block = extract_job_block(path, job_name)
    perm_idx = next(i for i, line in enumerate(block) if line == "    permissions:")
    perms: dict[str, str] = {}
    for line in block[perm_idx + 1 :]:
        if not line.strip():
            continue
        if not line.startswith("      "):
            break
        key, _, val = line.strip().partition(":")
        perms[key.strip()] = val.strip()
    return perms


def extract_step_env(path: Path, job_name: str, *, step_id: str) -> dict[str, str]:
    block = extract_job_block(path, job_name)
    step_start = next(i for i, line in enumerate(block) if line.strip() == f"id: {step_id}")
    env_idx = next(i for i in range(step_start, len(block)) if block[i].strip() == "env:")
    env_indent = len(block[env_idx]) - len(block[env_idx].lstrip())
    env_map: dict[str, str] = {}
    for line in block[env_idx + 1 :]:
        if not line.strip():
            continue
        if len(line) - len(line.lstrip()) <= env_indent:
            break
        key, _, val = line.strip().partition(":")
        env_map[key.strip()] = val.strip()
    return env_map


def extract_step_script(
    path: Path, job_name: str, *, step_id: str | None = None, step_name: str | None = None
) -> str:
    block = extract_job_block(path, job_name)
    step_start = None
    for i, line in enumerate(block):
        if step_id is not None and line.strip() == f"id: {step_id}":
            step_start = i
            break
        if step_name is not None and line.strip() == f"- name: {step_name}":
            step_start = i
            break
    if step_start is None:
        raise AssertionError(f"step not found in {path.name} job {job_name!r}")

    for i in range(step_start, len(block)):
        line = block[i]
        if line.strip() == "run: |":
            indent = len(line) - len(line.lstrip())
            body = []
            for raw in block[i + 1 :]:
                if raw.strip() and len(raw) - len(raw.lstrip()) <= indent:
                    break
                body.append(raw)
            return textwrap.dedent("\n".join(body)) + "\n"
    raise AssertionError(f"run: | block not found in {path.name} job {job_name!r}")


def graphql_pr(
    *, commits: list[tuple[str, str | None]], force_pushes: list[tuple[str, str | None] | None]
) -> Record:
    commit_nodes = []
    for oid, state in commits:
        status = {"context": {"state": state}} if state is not None else None
        commit_nodes.append({"commit": {"oid": oid, "status": status}})
    timeline_nodes: list[Record] = []
    for item in force_pushes:
        if item is None:
            timeline_nodes.append({"beforeCommit": None})
        else:
            oid, state = item
            status = {"context": {"state": state}} if state is not None else None
            timeline_nodes.append({"beforeCommit": {"oid": oid, "status": status}})
    return {
        "data": {
            "repository": {
                "pullRequest": {
                    "commits": {"nodes": commit_nodes},
                    "timelineItems": {"nodes": timeline_nodes},
                }
            }
        }
    }


class GateHarness(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.bin_dir = self.tmp / "bin"
        self.bin_dir.mkdir()
        gh_path = self.bin_dir / "gh"
        gh_path.write_text(FAKE_GH.format(python=sys.executable), encoding="utf-8")
        gh_path.chmod(gh_path.stat().st_mode | stat.S_IXUSR)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def run_left(
        self,
        fixture: Record,
        *,
        repo: str = "acme/widgets",
        workflow_id: str = "42",
        run_id: str = "200",
        head_sha: str = SHA_C,
        head_branch: str = "fix/topic",
        head_repo: str = "contrib/widgets",
    ) -> tuple[subprocess.CompletedProcess[str], dict[str, str], list[Record]]:
        fixture_path = self.tmp / "fixture.json"
        log_path = self.tmp / "gh.log"
        output_path = self.tmp / "github_output"
        fixture_path.write_text(json.dumps(fixture), encoding="utf-8")
        output_path.write_text("", encoding="utf-8")
        if log_path.exists():
            log_path.unlink()

        script = extract_step_script(GATE_WORKFLOW, "left", step_id="find")
        env = {
            **os.environ,
            "PATH": f"{self.bin_dir}:{os.environ.get('PATH', '')}",
            "FAKE_GH_FIXTURE": str(fixture_path),
            "FAKE_GH_LOG": str(log_path),
            "GITHUB_OUTPUT": str(output_path),
            "GH_TOKEN": "test-token",
            "REPO": repo,
            "WORKFLOW_ID": workflow_id,
            "RUN_ID": run_id,
            "HEAD_SHA": head_sha,
            "HEAD_BRANCH": head_branch,
            "HEAD_REPO": head_repo,
        }
        proc = subprocess.run(
            ["bash", "-c", script],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        outputs: dict[str, str] = {}
        for line in output_path.read_text(encoding="utf-8").splitlines():
            if "=" in line:
                k, _, v = line.partition("=")
                outputs[k] = v
        calls = (
            [json.loads(line) for line in log_path.read_text(encoding="utf-8").splitlines() if line.strip()]
            if log_path.exists()
            else []
        )
        return proc, outputs, calls

    def run_gate(
        self,
        fixture: Record,
        *,
        event_head: str,
        before_sha: str,
        repo: str = "acme/widgets",
        reviewer: str = "coderabbit",
        **overrides: str,
    ) -> tuple[subprocess.CompletedProcess[str], list[Record]]:
        fixture_path = self.tmp / "gate_fixture.json"
        log_path = self.tmp / "gate_gh.log"
        runner_temp = self.tmp / "runner_temp"
        runner_temp.mkdir(exist_ok=True)
        fixture_path.write_text(json.dumps(fixture), encoding="utf-8")
        if log_path.exists():
            log_path.unlink()

        script = extract_step_script(
            GATE_WORKFLOW,
            "gate",
            step_name="Set the ai-review status on the head commit",
        )
        env = {
            **os.environ,
            "PATH": f"{self.bin_dir}:{os.environ.get('PATH', '')}",
            "FAKE_GH_FIXTURE": str(fixture_path),
            "FAKE_GH_LOG": str(log_path),
            "RUNNER_TEMP": str(runner_temp),
            "GH_TOKEN": "test-token",
            "REPO": repo,
            "PR": "",
            "EVENT_HEAD_SHA": event_head,
            "QUEUE_HEAD_SHA": "",
            "QUEUE_BASE_REF": "",
            "REVIEWER": reviewer,
            "SKIP_COMMAND": "false",
            "SKIP_BODY": "",
            "SKIP_BY": "",
            "BEFORE_SHA": before_sha,
            "SCRIPT_BLOB": re.findall(r"SCRIPT_BLOB: ([a-f0-9]{40})", GATE_WORKFLOW.read_text())[0],
            "FAKE_BLOB": str(SCRIPT),
            **overrides,
        }
        proc = subprocess.run(
            ["bash", "-c", script],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        calls = (
            [json.loads(line) for line in log_path.read_text(encoding="utf-8").splitlines() if line.strip()]
            if log_path.exists()
            else []
        )
        return proc, calls


class TestAiReviewLeftLookup(GateHarness):
    def test_permissions_restore_actions_read(self) -> None:
        relay_perms = extract_permissions(RELAY_WORKFLOW, "gate")
        left_perms = extract_permissions(GATE_WORKFLOW, "left")
        self.assertEqual(relay_perms.get("actions"), "read")
        self.assertEqual(left_perms.get("actions"), "read")
        self.assertEqual(left_perms.get("contents"), "read")
        self.assertEqual(left_perms.get("pull-requests"), "read")
        self.assertEqual(left_perms.get("statuses"), "read")

    def test_left_step_env_wires_workflow_run_fields(self) -> None:
        step_env = extract_step_env(GATE_WORKFLOW, "left", step_id="find")
        self.assertEqual(step_env.get("WORKFLOW_ID"), "${{ github.event.workflow_run.workflow_id }}")
        self.assertEqual(step_env.get("RUN_ID"), "${{ github.event.workflow_run.id }}")
        self.assertEqual(step_env.get("HEAD_SHA"), "${{ github.event.workflow_run.head_sha }}")
        self.assertEqual(step_env.get("HEAD_BRANCH"), "${{ github.event.workflow_run.head_branch }}")
        self.assertEqual(
            step_env.get("HEAD_REPO"), "${{ github.event.workflow_run.head_repository.full_name }}"
        )

    def test_gate_job_does_not_run_when_left_fails(self) -> None:
        gate_block = "\n".join(extract_job_block(GATE_WORKFLOW, "gate"))
        self.assertIn("needs.left.result == 'success' || needs.left.result == 'skipped'", gate_block)

    def test_rechecks_failed_shared_head_left_with_one_pr(self) -> None:
        # PR #10 and fork PR #11 shared head A (which failed because two PRs shared it).
        # Fork PR #11 pushes C. Passing-commit lookup skips A because A's status is FAILURE,
        # so the run-history lookup must select A and gate must re-evaluate PR #10 on its own.
        fixture = {
            "workflow_runs_pages": {
                "1": [
                    {"id": 200, "head_sha": SHA_C, "head_repository": {"full_name": "contrib/widgets"}},
                    {"id": 150, "head_sha": SHA_A, "head_repository": {"full_name": "contrib/widgets"}},
                ]
            },
            "open_pulls": [
                {"number": 10, "head": {"sha": SHA_A, "repo": {"full_name": "acme/widgets"}}},
                {"number": 11, "head": {"sha": SHA_C, "repo": {"full_name": "contrib/widgets"}}},
            ],
            "graphql": {
                "11": graphql_pr(
                    commits=[(SHA_A, "FAILURE"), (SHA_C, "PENDING")],
                    force_pushes=[],
                )
            },
            "pull_by_number": {
                "10": {
                    "number": 10,
                    "state": "open",
                    "head": {"sha": SHA_A, "repo": {"full_name": "acme/widgets"}},
                    "user": {"login": "alice", "type": "User"},
                    "labels": [],
                    "body": "",
                }
            },
            "statuses": {SHA_A: []},
            "reviews": {
                "10": [
                    {
                        "user": {"login": "coderabbitai[bot]"},
                        "commit_id": SHA_A,
                        "state": "APPROVED",
                    }
                ]
            },
        }
        proc, outputs, _ = self.run_left(fixture, run_id="200", head_sha=SHA_C)
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        targets = json.loads(outputs.get("targets", "[]"))
        self.assertEqual(targets, ["head", SHA_A])

        gate_proc, gate_calls = self.run_gate(fixture, event_head=SHA_C, before_sha=SHA_A)
        self.assertEqual(gate_proc.returncode, 0, gate_proc.stdout + gate_proc.stderr)
        status_posts = [
            c for c in gate_calls if c["method"] == "POST" and c["endpoint"].endswith(f"/statuses/{SHA_A}")
        ]
        self.assertEqual(len(status_posts), 1)
        self.assertEqual(status_posts[0]["fields"]["state"], "success")
        self.assertEqual(status_posts[0]["fields"]["target_url"], "https://github.com/acme/widgets/pull/10")

    def test_only_the_dependabot_app_is_exempt(self) -> None:
        for login, state, description in (
            ("dependabot[bot]", "success", "Dependabot PR: no AI review needed"),
            ("dependabot", "pending", "Waiting for coderabbit"),
        ):
            with self.subTest(login=login):
                pull = {
                    "number": 10,
                    "state": "open",
                    "head": {"sha": SHA_A, "repo": {"full_name": "acme/widgets"}},
                    "user": {"login": login},
                    "labels": [],
                    "body": "",
                }
                fixture = {"open_pulls": [pull], "pull_by_number": {"10": pull}}
                proc, calls = self.run_gate(fixture, event_head=SHA_A, before_sha="")
                self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
                posts = [c for c in calls if c["method"] == "POST"]
                self.assertEqual([c["fields"]["state"] for c in posts], [state])
                self.assertIn(description, posts[0]["fields"]["description"])

    def test_rechecks_passing_head_hidden_by_conflicted_ff_and_force_push(self) -> None:
        # Head A passed in an earlier pull_request run. Fast-forward B arrived during a
        # merge conflict so no pull_request run exists for B. A rebase force-pushed C,
        # replacing both A and B. C's commits lack A and the force push's beforeCommit is B.
        fixture = {
            "workflow_runs_pages": {
                "1": [
                    {"id": 200, "head_sha": SHA_C, "head_repository": {"full_name": "contrib/widgets"}},
                    {"id": 150, "head_sha": SHA_A, "head_repository": {"full_name": "contrib/widgets"}},
                ]
            },
            "open_pulls": [
                {"number": 11, "head": {"sha": SHA_C, "repo": {"full_name": "contrib/widgets"}}},
            ],
            "graphql": {
                "11": graphql_pr(
                    commits=[(SHA_C, None)],
                    force_pushes=[(SHA_B, None)],
                )
            },
        }
        proc, outputs, _ = self.run_left(fixture, run_id="200", head_sha=SHA_C)
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        targets = json.loads(outputs.get("targets", "[]"))
        self.assertEqual(targets, ["head", SHA_A])

        gate_proc, gate_calls = self.run_gate(fixture, event_head=SHA_C, before_sha=SHA_A)
        self.assertEqual(gate_proc.returncode, 0, gate_proc.stdout + gate_proc.stderr)
        status_posts = [
            c for c in gate_calls if c["method"] == "POST" and c["endpoint"].endswith(f"/statuses/{SHA_A}")
        ]
        self.assertEqual(len(status_posts), 1)
        self.assertEqual(status_posts[0]["fields"]["state"], "failure")
        self.assertIn("No open pull request has head", status_posts[0]["fields"]["description"])

    def test_deduplicates_when_both_lookups_find_same_head(self) -> None:
        fixture = {
            "workflow_runs_pages": {
                "1": [
                    {"id": 200, "head_sha": SHA_C, "head_repository": {"full_name": "contrib/widgets"}},
                    {"id": 150, "head_sha": SHA_A, "head_repository": {"full_name": "contrib/widgets"}},
                ]
            },
            "open_pulls": [
                {"number": 11, "head": {"sha": SHA_C, "repo": {"full_name": "contrib/widgets"}}},
            ],
            "graphql": {
                "11": graphql_pr(
                    commits=[(SHA_A, "SUCCESS"), (SHA_C, "SUCCESS")],
                    force_pushes=[(SHA_A, "SUCCESS")],
                )
            },
        }
        proc, outputs, _ = self.run_left(fixture, run_id="200", head_sha=SHA_C)
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        targets = json.loads(outputs.get("targets", "[]"))
        self.assertEqual(targets, ["head", SHA_A])

    def test_combines_distinct_heads_and_excludes_current_head(self) -> None:
        # Earlier run had B (failed); PR history also has earlier passing commit A and
        # force-pushed passing commit D, plus current head C (already passing).
        fixture = {
            "workflow_runs_pages": {
                "1": [
                    {"id": 200, "head_sha": SHA_C, "head_repository": {"full_name": "contrib/widgets"}},
                    {"id": 180, "head_sha": SHA_B, "head_repository": {"full_name": "contrib/widgets"}},
                ]
            },
            "open_pulls": [
                {"number": 11, "head": {"sha": SHA_C, "repo": {"full_name": "contrib/widgets"}}},
            ],
            "graphql": {
                "11": graphql_pr(
                    commits=[(SHA_A, "SUCCESS"), (SHA_B, "FAILURE"), (SHA_C, "SUCCESS")],
                    force_pushes=[(SHA_D, "SUCCESS"), None],
                )
            },
        }
        proc, outputs, _ = self.run_left(fixture, run_id="200", head_sha=SHA_C)
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        targets = json.loads(outputs.get("targets", "[]"))
        self.assertEqual(targets, ["head", SHA_B, SHA_A, SHA_D])

    def test_skips_same_head_other_forks_and_newer_runs_across_pages(self) -> None:
        fixture = {
            "workflow_runs_pages": {
                "1": [
                    # Newer run than RUN_ID must be ignored.
                    {"id": 250, "head_sha": SHA_E, "head_repository": {"full_name": "contrib/widgets"}},
                    # Current run and an earlier run on the same HEAD_SHA must be skipped.
                    {"id": 200, "head_sha": SHA_C, "head_repository": {"full_name": "contrib/widgets"}},
                    {"id": 195, "head_sha": SHA_C, "head_repository": {"full_name": "contrib/widgets"}},
                    # Other fork and deleted-fork runs on the same branch name must be ignored.
                    {"id": 190, "head_sha": SHA_D, "head_repository": {"full_name": "other/widgets"}},
                    {"id": 185, "head_sha": SHA_D, "head_repository": None},
                ],
                "2": [
                    {"id": 140, "head_sha": SHA_A, "head_repository": {"full_name": "contrib/widgets"}},
                    {"id": 120, "head_sha": SHA_B, "head_repository": {"full_name": "contrib/widgets"}},
                ],
            },
            "open_pulls": [
                {"number": 11, "head": {"sha": SHA_C, "repo": {"full_name": "contrib/widgets"}}},
            ],
            "graphql": {
                "11": graphql_pr(commits=[(SHA_C, None)], force_pushes=[]),
            },
        }
        proc, outputs, calls = self.run_left(fixture, run_id="200", head_sha=SHA_C)
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        targets = json.loads(outputs.get("targets", "[]"))
        self.assertEqual(targets, ["head", SHA_A])
        run_calls = [c for c in calls if c["endpoint"].endswith("/runs")]
        self.assertEqual([c["fields"]["page"] for c in run_calls], ["1", "2"])
        self.assertEqual(run_calls[0]["fields"]["event"], "pull_request")
        self.assertEqual(run_calls[0]["fields"]["branch"], "fix/topic")

    def test_no_earlier_distinct_head_or_passing_commit_writes_no_targets(self) -> None:
        fixture = {
            "workflow_runs_pages": {
                "1": [
                    {"id": 200, "head_sha": SHA_C, "head_repository": {"full_name": "contrib/widgets"}},
                    {"id": 195, "head_sha": SHA_C, "head_repository": {"full_name": "contrib/widgets"}},
                ],
                "2": [],
            },
            "open_pulls": [
                {"number": 11, "head": {"sha": SHA_C, "repo": {"full_name": "contrib/widgets"}}},
            ],
            "graphql": {
                "11": graphql_pr(commits=[(SHA_C, None)], force_pushes=[]),
            },
        }
        proc, outputs, _ = self.run_left(fixture, run_id="200", head_sha=SHA_C)
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        self.assertNotIn("targets", outputs)

    def test_walks_past_1000_runs_via_created_cursor(self) -> None:
        # Ten full pages of repeated runs on HEAD_SHA fill GitHub's 1000-result window.
        # The lookup must advance the `created` cursor to the oldest timestamp on page 10
        # and recover the older distinct head SHA_A in the next window.
        window1 = {
            str(page): [
                {
                    "id": 2000 - page,
                    "head_sha": SHA_C,
                    "created_at": f"2026-12-18T05:{60 - page:02d}:00Z",
                    "head_repository": {"full_name": "contrib/widgets"},
                }
            ]
            for page in range(1, 11)
        }
        window2 = {
            "1": [
                {
                    "id": 1990,
                    "head_sha": SHA_C,
                    "created_at": "2026-12-18T05:50:00Z",
                    "head_repository": {"full_name": "contrib/widgets"},
                },
                {
                    "id": 1500,
                    "head_sha": SHA_A,
                    "created_at": "2026-12-18T04:00:00Z",
                    "head_repository": {"full_name": "contrib/widgets"},
                },
            ]
        }
        fixture = {
            "workflow_runs_windows": {
                "": window1,
                "<=2026-12-18T05:50:00Z": window2,
            },
            "open_pulls": [
                {"number": 11, "head": {"sha": SHA_C, "repo": {"full_name": "contrib/widgets"}}},
            ],
            "graphql": {
                "11": graphql_pr(commits=[(SHA_C, None)], force_pushes=[]),
            },
        }
        proc, outputs, calls = self.run_left(fixture, run_id="2000", head_sha=SHA_C)
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        targets = json.loads(outputs.get("targets", "[]"))
        self.assertEqual(targets, ["head", SHA_A])
        run_calls = [c for c in calls if c["endpoint"].endswith("/runs")]
        self.assertEqual(len(run_calls), 11)
        self.assertNotIn("created", run_calls[0]["fields"])
        self.assertEqual(run_calls[10]["fields"]["created"], "<=2026-12-18T05:50:00Z")
        self.assertEqual(run_calls[10]["fields"]["page"], "1")

    def test_stalled_created_cursor_fails_closed(self) -> None:
        pages = {
            str(page): [
                {
                    "id": 199 - page,
                    "head_sha": SHA_D,
                    "created_at": "2026-12-18T06:00:00Z",
                    "head_repository": {"full_name": "other/widgets"},
                }
            ]
            for page in range(1, 11)
        }
        fixture = {
            "workflow_runs_pages": pages,
            "open_pulls": [],
            "graphql": {},
        }
        proc, outputs, _ = self.run_left(fixture, run_id="200", head_sha=SHA_C)
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("scan limit", proc.stderr)
        self.assertNotIn("targets", outputs)

    def test_invalid_earlier_run_sha_fails_closed(self) -> None:
        for bad_sha in ("not-a-sha", "next", "end", None):
            with self.subTest(bad_sha=bad_sha):
                fixture = {
                    "workflow_runs_pages": {
                        "1": [
                            {
                                "id": 150,
                                "head_sha": bad_sha,
                                "head_repository": {"full_name": "contrib/widgets"},
                            },
                        ]
                    },
                    "open_pulls": [],
                    "graphql": {},
                }
                proc, outputs, _ = self.run_left(fixture, run_id="200", head_sha=SHA_C)
                self.assertNotEqual(proc.returncode, 0)
                self.assertIn("not a commit SHA", proc.stderr)
                self.assertNotIn("targets", outputs)

    def test_deleted_fork_skips_lookups_cleanly(self) -> None:
        fixture: Record = {
            "workflow_runs_pages": {},
            "open_pulls": [],
            "graphql": {},
        }
        proc, outputs, calls = self.run_left(
            fixture, run_id="200", head_sha=SHA_C, head_repo="", head_branch=""
        )
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        self.assertNotIn("targets", outputs)
        self.assertEqual(calls, [])

    def test_missing_branch_for_live_fork_fails_closed(self) -> None:
        fixture: Record = {
            "workflow_runs_pages": {},
            "open_pulls": [],
            "graphql": {},
        }
        proc, outputs, calls = self.run_left(
            fixture,
            run_id="200",
            head_sha=SHA_C,
            head_repo="contrib/widgets",
            head_branch="",
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("no head branch", proc.stderr)
        self.assertNotIn("targets", outputs)
        self.assertEqual(calls, [])


RABBIT = "coderabbitai[bot]"
DEER = "heydeer[bot]"
CODEX = "chatgpt-codex-connector[bot]"
COPILOT = "copilot-pull-request-reviewer[bot]"
LINE = "Reviewed with review-loop: 2 rounds with a reviewer"
NOW = "2026-12-21T13:00:00Z"


def review(bot: str = RABBIT, state: str = "APPROVED", head: str = SHA_A) -> Record:
    return {"user": {"login": bot}, "state": state, "commit_id": head}


def check(result: str, title: str = "", *, rabbit: bool = False) -> Record:
    return {
        "id": 1,
        "head_sha": SHA_A,
        "app": {"slug": "coderabbitai" if rabbit else "heydeer"},
        "name": "CodeRabbit" if rabbit else "HeyDeer Review",
        "status": "completed",
        "conclusion": result,
        "output": {"title": title},
    }


def marker(status: str, head: str = SHA_A) -> Record:
    data = {"code_review": {"commit_sha": head, "status": status}}
    return {
        "user": {"login": CODEX},
        "body": f"<!-- codex-review-state:v1 {json.dumps(data)} -->",
        "created_at": NOW,
        "updated_at": NOW,
    }


class TestHeadVerdict(GateHarness):
    def setUp(self) -> None:
        super().setUp()
        self.pr: Record = {
            "number": 10,
            "state": "open",
            "head": {"sha": SHA_A, "repo": {"full_name": "acme/widgets"}},
            "user": {"login": "ottoops-agents[bot]", "type": "Bot"},
            "labels": [],
            "body": "",
        }
        self.fixture: Record = {"open_pulls": [self.pr], "pull_by_number": {"10": self.pr}}

    def expect(self, state: str, *reviews: Record, chain: str = "heydeer", **env: str) -> str:
        self.fixture["reviews"] = {"10": reviews}
        proc, calls = self.run_gate(self.fixture, event_head=SHA_A, before_sha="", reviewer=chain, **env)
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        posts = [c for c in calls if c["method"] == "POST"]
        self.assertTrue(posts)
        self.assertEqual(posts[-1]["endpoint"], f"repos/acme/widgets/statuses/{SHA_A}")
        self.assertEqual(posts[-1]["fields"]["state"], state, proc.stdout)
        return str(posts[-1]["fields"]["description"])

    def test_unlisted_approval_overrides_wait_even_for_bad_configuration(self) -> None:
        self.fixture["runs"] = [check("skipped", "Not enough credits")]
        for chain in ("heydeer", "codex,copilot", "unknown", ""):
            with self.subTest(chain=chain):
                self.assertIn("CodeRabbit", self.expect("success", review(), chain=chain))

    def test_any_rejection_beats_pass_and_provenance_even_on_later_page(self) -> None:
        self.pr["body"] = LINE
        self.fixture.update(runs=[check("skipped", "Not enough credits")], comments=[marker("completed")])
        for bot in (RABBIT, DEER, CODEX, COPILOT):
            with self.subTest(bot=bot):
                self.fixture["more_reviews"] = [[review(bot, "CHANGES_REQUESTED"), review(bot, "COMMENTED")]]
                self.assertIn("requested changes", self.expect("failure", review()))

    def test_replaced_dismissed_and_stale_verdicts(self) -> None:
        self.expect("success", review(state="CHANGES_REQUESTED"), review())
        self.expect("pending", review(), review(state="DISMISSED"), review(COPILOT, "DISMISSED"))
        self.fixture.update(
            runs=[dict(check("success"), head_sha=SHA_B)],
            comments=[marker("completed", SHA_B), marker("failed", SHA_B)],
        )
        self.expect("pending", review(head=SHA_B), review(COPILOT, "CHANGES_REQUESTED", SHA_B), review(DEER))
        self.expect("success", review(COPILOT, "COMMENTED"), review(state="CHANGES_REQUESTED", head=SHA_B))

    def test_heydeer_needs_both_the_latest_official_check_and_this_pr_review(self) -> None:
        self.fixture["runs"] = [dict(check("success"), id=2), check("failure")]
        self.expect("pending")
        for state in ("PENDING", "DISMISSED"):
            self.expect("pending", review(DEER, state))
        self.expect("pending", review(DEER, "COMMENTED", SHA_B))
        self.expect("success", review(DEER, "COMMENTED"), chain="coderabbit")
        for run in (
            dict(check("success"), app={"slug": "not-heydeer"}),
            dict(check("success"), app={"slug": None}),
            dict(check("success"), name="Other"),
            dict(check("success"), status="in_progress"),
            check("cancelled"),
        ):
            with self.subTest(run=run):
                self.fixture["runs"] = [run]
                self.expect("pending", review(DEER))

    def test_check_failures_block_but_green_coderabbit_check_alone_never_passes(self) -> None:
        self.fixture["runs"] = [check("success", rabbit=True)]
        self.expect("pending")
        for rabbit in (True, False):
            self.fixture["runs"] = [check("failure", "Rate limit exceeded", rabbit=rabbit)]
            self.expect("failure", review(COPILOT, "COMMENTED"), chain="copilot")
        self.fixture["runs"] = [dict(check("failure"), app={"slug": "other"})]
        self.expect("success", review())

    def test_codex_edited_marker_and_failure(self) -> None:
        self.fixture["comments"] = [
            dict(marker("completed"), updated_at="2026-12-21T14:00:00Z"),
            marker("failed"),
        ]
        self.expect("success")
        self.fixture["comments"] = [marker("failed")]
        self.expect("failure", review())
        self.fixture["comments"] = [
            dict(marker("completed"), body="<!-- codex-review-state:v1 {bad} -->"),
            dict(marker("completed"), user={"login": "someone"}),
        ]
        self.expect("pending")
        self.expect("success", review(CODEX))

    def test_only_listed_reviewers_control_retry_and_throttling(self) -> None:
        self.fixture["runs"] = [check("skipped", "Not enough credits")]
        self.assertIn("@codex review", self.expect("pending", chain=" HeyDeer, CODEX, copilot "))
        self.pr["body"] = LINE
        self.assertIn("review-loop", self.expect("success"))
        self.expect("failure", review(COPILOT, "CHANGES_REQUESTED"))
        self.fixture["runs"] = [dict(check("skipped", "Not enough credits"), app={"slug": "other"})]
        self.expect("pending")

    def test_only_recent_coderabbit_limit_notices_enable_fallback(self) -> None:
        self.pr["body"] = LINE
        notice = {
            "user": {"login": RABBIT},
            "body": "Rate limit exceeded",
            "created_at": NOW,
            "updated_at": NOW,
        }
        self.fixture["comments"] = [dict(notice, created_at="2026-12-21T11:00:00Z")]
        self.expect("pending", chain="coderabbit")
        self.fixture["comments"] = [notice]
        self.assertIn("review-loop", self.expect("success", chain="coderabbit"))

    def test_copilot_review_prose_is_not_a_limit_notice(self) -> None:
        for body in (
            "The retry logic now handles Too Many Requests responses.",
            "Usage limit reached errors are now caught before the retry.",
            "Rate limit exceeded errors now trigger retries.",
            "## Pull request overview\n\nThe updated client handles rate-limited requests.",
        ):
            with self.subTest(body=body):
                comment = dict(review(COPILOT, "COMMENTED"), body=body)
                self.assertIn("Copilot reviewed", self.expect("success", comment))

    def test_copilot_limit_notice_does_not_count_as_review(self) -> None:
        for body in (
            "Usage limit reached",
            "Rate limit exceeded. Please try again later.",
            "You've reached your Copilot usage limit.",
            (
                "Copilot was unable to review this pull request because the requester has "
                "insufficient remaining quota.\n\nSee billing help."
            ),
            (
                "Copilot was unable to review this pull request because the user who requested "
                "the review has reached their quota limit."
            ),
        ):
            with self.subTest(body=body):
                comment = dict(review(COPILOT, "COMMENTED"), body=body)
                self.assertIn("credit/rate-limited", self.expect("pending", comment, chain="copilot"))

    def test_copilot_unavailable_without_quota_evidence_cannot_use_provenance(self) -> None:
        self.pr["body"] = LINE
        for body in (
            "Copilot was unable to review this pull request. Please try again later.",
            "Copilot was unable to review this pull request because the user who requested the review is ineligible.",
            "Copilot encountered an error and was unable to review this pull request. You can try again.",
            "Copilot wasn't able to review this pull request because it exceeds the maximum number of files (300).",
        ):
            with self.subTest(body=body):
                notice = dict(review(COPILOT, "COMMENTED"), body=body)
                self.assertIn("Waiting for copilot", self.expect("pending", notice, chain="copilot"))

    def test_copilot_throttled_retry_keeps_the_current_head_verdict(self) -> None:
        notice = dict(review(COPILOT, "COMMENTED"), body="Usage limit reached")
        for state in ("APPROVED", "COMMENTED"):
            with self.subTest(state=state):
                self.expect("success", review(COPILOT, state), notice)
        self.expect("failure", review(COPILOT, "CHANGES_REQUESTED"), notice)
        self.expect("pending", review(COPILOT), review(COPILOT, "DISMISSED"), notice)
        self.expect("pending", review(COPILOT, head=SHA_B), notice)

    def test_all_four_throttled_need_provenance(self) -> None:
        chain = "heydeer,coderabbit,codex,copilot"
        comment = marker("skipped")
        comment["body"] += " Not enough credits"
        self.fixture.update(
            runs=[
                check("skipped", "Not enough credits"),
                check("neutral", "Rate limit exceeded", rabbit=True),
            ],
            comments=[comment],
        )
        limited = dict(review(COPILOT, "COMMENTED"), body="Usage limit reached")
        self.assertIn(chain, self.expect("pending", limited, chain=chain))
        self.pr["body"] = LINE
        self.assertIn("review-loop", self.expect("success", limited, chain=chain))

    def test_provenance_requires_first_party_same_repo_and_unfenced_line(self) -> None:
        self.fixture["runs"] = [check("skipped", "Not enough credits")]
        for body in (f"~~~~\n~~~\n{LINE}\n~~~~", LINE.replace("2", "0")):
            self.pr["body"] = body
            self.expect("pending")
        self.pr["body"] = LINE
        self.pr["head"]["repo"] = {"full_name": "fork/widgets"}
        self.expect("pending")
        self.pr["head"]["repo"] = {"full_name": "acme/widgets"}
        self.pr["user"] = {"login": "other[bot]", "type": "Bot"}
        self.expect("pending")
        self.pr["user"] = {"login": "alice", "type": "User"}
        self.expect("pending")
        self.fixture["permission"] = "maintain"
        self.expect("success")

    def test_skip_is_durable_and_requires_permission_and_exact_head(self) -> None:
        env = {
            "PR": "10",
            "SKIP_COMMAND": "true",
            "SKIP_BODY": f"/ai-review skip {SHA_A}",
            "SKIP_BY": "alice",
        }
        self.expect("pending", **env)
        self.fixture["permission"] = "write"
        self.expect("pending", **dict(env, SKIP_BODY=f"/ai-review skip {SHA_B}"))
        self.assertIn("Skipped by", self.expect("success", review(state="CHANGES_REQUESTED"), **env))
        self.assertIn("github.event.sender.type == 'User'", GATE_WORKFLOW.read_text())
        self.assertIn("!github.event.comment.performed_via_github_app", GATE_WORKFLOW.read_text())

    def test_label_requires_human_writer_and_release_is_exempt(self) -> None:
        label = {"name": "ai-review-skip"}
        self.pr["labels"] = [label]
        actor = {"login": "alice", "type": "User"}
        event = {"id": 1, "actor": actor, "label": label, "event": "labeled"}
        self.fixture["events"] = [event]
        self.expect("pending")
        self.fixture["permission"] = "write"
        self.expect("success")
        self.fixture["events"] = [dict(event, performed_via_github_app={"slug": "app"})]
        self.expect("pending")
        self.pr["user"] = {"login": "ottoops-release-bot[bot]"}
        self.assertIn("Release PR", self.expect("success"))

    def test_shared_head_blocks_even_an_approved_pr(self) -> None:
        self.fixture["open_pulls"].append(dict(self.pr, number=11))
        self.assertIn("share head", self.expect("failure", review()))

    def test_queue_rechecks_the_status_for_the_queued_revision(self) -> None:
        entry = {
            "headCommit": {"oid": SHA_C, "parents": {"nodes": [{"oid": SHA_B}, {"oid": SHA_A}]}},
            "baseCommit": {"oid": SHA_B},
            "pullRequest": {"number": 10, "headRefOid": SHA_D},
        }
        status = {
            "context": "ai-review",
            "state": "success",
            "creator": {"login": "github-actions[bot]"},
            "target_url": "https://github.com/acme/widgets/pull/10",
        }
        self.fixture["graphql"] = {
            "": {"data": {"repository": {"mergeQueue": {"entries": {"nodes": [entry]}}}}}
        }
        self.fixture["statuses"] = {SHA_A: [status]}
        self.fixture["after_post"] = {"statuses": {SHA_A: [dict(status, state="failure")]}}
        proc, calls = self.run_gate(
            self.fixture, event_head="", before_sha="", QUEUE_HEAD_SHA=SHA_C, QUEUE_BASE_REF="refs/heads/main"
        )
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        posts = [c for c in calls if c["method"] == "POST"]
        self.assertEqual([c["fields"]["state"] for c in posts], ["success", "failure"])
        self.assertTrue(all(c["endpoint"].endswith(f"/statuses/{SHA_C}") for c in posts))

    def test_rejection_after_post_replaces_success(self) -> None:
        self.fixture.update(
            reviews={"10": [review()]}, after_post={"reviews": {"10": [review(COPILOT, "CHANGES_REQUESTED")]}}
        )
        proc, calls = self.run_gate(self.fixture, event_head=SHA_A, before_sha="")
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        self.assertEqual(
            [c["fields"]["state"] for c in calls if c["method"] == "POST"], ["success", "failure"]
        )

    def test_missing_reviews_replace_a_pass_with_error(self) -> None:
        self.fixture.update(reviews={"10": [review()]}, after_post={"reviews_error": True})
        proc, calls = self.run_gate(self.fixture, event_head=SHA_A, before_sha="")
        self.assertNotEqual(proc.returncode, 0)
        self.assertEqual([c["fields"]["state"] for c in calls if c["method"] == "POST"], ["success", "error"])

    def test_pinned_blob_must_match_before_execution(self) -> None:
        self.assertNotIn("actions/checkout", GATE_WORKFLOW.read_text())
        self.fixture["bad_blob"] = True
        proc, calls = self.run_gate(self.fixture, event_head=SHA_A, before_sha="")
        self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
        self.assertTrue(any("/git/blobs/" in c["endpoint"] for c in calls))
        self.assertFalse(any(c["method"] == "POST" for c in calls))


if __name__ == "__main__":
    unittest.main()
