from __future__ import annotations

import concurrent.futures
import shutil
import subprocess
import unittest

from test_cargo_lane import LaneHarness


@unittest.skipUnless(shutil.which("jq") and shutil.which("flock"), "needs jq and flock")
class AgentRoutingTest(LaneHarness):
    def test_one_hundred_mixed_agent_runs_never_start_a_local_job(self) -> None:
        self.set_config(offload_repos="OttoOps/drawbar:100000:100000", offload_min_rustc="100000",
                        offload_min_mem_avail_gib="0", local_slot_wait="0")
        (self.shim_bin / "browser-lane").symlink_to(self.lane / "bin" / "browser-lane")
        cases = [
            ("test", [], 75, {"FAKE_BOAT_NO_STARTS": "1"}),
            ("clippy", ["--all-targets"], 77, {"CARGO_LANE": "local"}),
            ("nextest", ["run"], 77, {"CARGO_LANE_ACTIVE": "1"}),
            ("build", ["--release"], 77, {"CARGO_LANE": "off"}),
            ("check", [], 77, {"CARGO_LANE": "bypass"}),
            ("rustc", [], 75, {"FAKE_BOAT_NO_STARTS": "1"}),
            ("test", ["--no-run"], 75, {"FAKE_BOAT_NO_STARTS": "1"}),
            ("mutants", [], 77, {"CARGO_LANE": "local"}),
            ("browser", [], 77, {"BROWSER_LANE": "local"}),
            ("browser", [], 77, {"BROWSER_LANE_RUN": "local"}),
        ]

        def run(index: int) -> tuple[int, int, int]:
            sub, args, expected, env = cases[index % len(cases)]
            env = dict(env, DRAWBAR_AGENT_POLICY="boat", T3CODE_THREAD_ID=f"agent-{index}")
            if sub == "browser":
                r = subprocess.run(["browser-lane", "--", "cargo", "test"], cwd=self.repo, env=self.env(**env),
                                   capture_output=True, text=True, check=False, timeout=60)
            else:
                r = self.cargo(sub, *args, **env)
            return index, expected, r.returncode

        with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
            runs = list(pool.map(run, range(100)))
        self.assertEqual(len(runs), 100)
        self.assertEqual(len(self.calls("cargo")), 0, self.calls("cargo")[:10])
        self.assertEqual(len(self.calls("systemd-run")), 0)
        self.assertEqual([(i, want, got) for i, want, got in runs if want != got], [])
        self.assertEqual(len([r for r in self.decisions() if r["decision"] == "local-refused"]), 70)
        self.assertEqual(len([r for r in self.decisions() if r["decision"] == "busy"]), 30)
