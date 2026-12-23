"""End-to-end tests of `belay deploy` against the stubs and a fake engine (harness.py): the run
order, hooks, waves, outside-in checks, restarts, interrupts and the sudo passwords."""

import json
import os
import signal
import subprocess
import time
import unittest

from harness import (
    BELAY,
    TOPLEVELS,
    TRIAL_ID,
    answer,
    belay,
    calls_in,
    deploying,
    engine,
    engine_calls,
    index_of,
    inventory,
    new,
    prepared,
    repository,
    summary,
    trial,
)

ALL = ["canary", "web-1", "web-2", "gw"]
# The privileged commands' sudo, which reads the password from stdin.
STDIN_SUDO = ["sudo", "-k", "--prompt=", "--stdin"]
CHECKED = inventory(
    web_1={"checks": {"http": {"command": ["check", "http", "{host}", "{address}"]}}}
)


def hook(name, *specs):
    return ["hook", name, *specs]


def settings(password=True, **hooks):
    """Settings with these hooks, each given as its command."""
    chosen = {
        "hooks": {
            point: {name: {"command": command} for name, command in named.items()}
            for point, named in hooks.items()
        }
    }
    if password:
        chosen["sudo"] = {"passwordCommand": ["pw"]}
    return chosen


def hook_calls(run, point=None):
    return [
        call
        for call in run.calls
        if call["program"] == "hook" and point in (None, call["point"])
    ]


def is_engine(verb, address=None):
    def matches(call):
        if call["program"] != "ssh":
            return False
        command = call["command"]
        if command[:1] == ["sudo"]:
            command = command[7:]
        return (
            bool(command)
            and command[0].endswith("/bin/belay-host")
            and command[1] == verb
            and address in (None, call["address"])
        )

    return matches


class RunOrder(unittest.TestCase):
    def test_a_healthy_run(self):
        run = belay(
            "deploy",
            "--all",
            inventory=CHECKED,
            fixture=deploying(),
            settings=settings(
                beforeRun={"20-b": hook("20-b"), "10-a": hook("10-a")},
                beforeBuild={"10": hook("build")},
                beforeActivate={"10": hook("activate")},
                afterHost={"10": hook("after")},
                afterRun={"10": hook("end")},
            ),
        )
        self.assertEqual(run.code, 0, run.err)
        rows = summary(run)
        self.assertEqual(sorted(rows), sorted(ALL))
        for host in ALL:
            self.assertEqual(rows[host][2], "kept", run.out)
            self.assertEqual(rows[host][4:], ["new", "new"], run.out)

        programs = [call["program"] for call in run.calls]
        first_ssh = programs.index("ssh")
        self.assertEqual(
            [
                (c["name"], c["point"])
                for c in run.calls[:first_ssh]
                if c["program"] == "hook"
            ],
            [("10-a", "beforeRun"), ("20-b", "beforeRun")],
        )
        self.assertEqual(programs.count("pw"), 1)
        toplevels = index_of(
            run,
            lambda c: (
                c["program"] == "nix"
                and "eval" in c["argv"]
                and "toplevel.drvPath" in c["argv"][-1]
            ),
        )
        before_build = hook_calls(run, "beforeBuild")
        self.assertEqual(sorted(c["host"] for c in before_build), sorted(ALL))
        self.assertLess(run.calls.index(before_build[-1]), toplevels)
        self.assertLess(programs.index("pw"), run.calls.index(before_build[0]))

        last_copy = max(
            i
            for i, c in enumerate(run.calls)
            if c["program"] == "nix" and "copy" in c["argv"]
        )
        starts = engine_calls(run, "start")
        self.assertEqual(starts[0][0], "canary")
        self.assertEqual(starts[-1][0], "gw.tail.example.net")
        self.assertLess(last_copy, index_of(run, is_engine("start")))
        for _, _, command, _ in starts:
            self.assertEqual(command[1:], ["start", "--confirm", "remote", "--json"])

        for host, address in [("web-1", "web-1"), ("gw", "gw.tail.example.net")]:
            activate = index_of(
                run,
                lambda c, h=host: (
                    c["program"] == "hook"
                    and c["point"] == "beforeActivate"
                    and c["host"] == h
                ),
            )
            start = index_of(run, is_engine("start", address))
            confirm = index_of(run, is_engine("confirm", address))
            after = index_of(
                run,
                lambda c, h=host: (
                    c["program"] == "hook"
                    and c["point"] == "afterHost"
                    and c["host"] == h
                ),
            )
            self.assertLess(activate, start)
            self.assertLess(start, confirm)
            self.assertLess(confirm, after)
        self.assertEqual(run.calls[-1]["program"], "hook")
        self.assertEqual(run.calls[-1]["point"], "afterRun")

        check = index_of(run, lambda c: c["program"] == "check")
        self.assertEqual(run.calls[check]["argv"], ["http", "web-1", "web-1"])
        self.assertLess(check, index_of(run, is_engine("confirm", "web-1")))
        for address, _, command, call in engine_calls(run, "confirm"):
            self.assertIn("ControlPath=none", call["options"])
            self.assertEqual(command[2:], ["--id", TRIAL_ID, "--json"])
        fresh_logins = [
            c
            for c in run.ssh()
            if c["command"][-1:] == ["true"] and "ControlPath=none" in c["options"]
        ]
        self.assertEqual(
            sorted({c["address"] for c in fresh_logins}),
            sorted(["canary", "web-1", "web-2", "gw.tail.example.net"]),
        )

        [activate] = [
            c for c in hook_calls(run, "beforeActivate") if c["host"] == "web-1"
        ]
        event = activate["input"]
        self.assertEqual(event["version"], 1)
        self.assertEqual(sorted(event["run"]["hosts"]), sorted(ALL))
        self.assertTrue(event["run"]["id"])
        self.assertEqual(
            event["host"],
            {
                "name": "web-1",
                "address": "web-1",
                "user": None,
                "system": "x86_64-linux",
                "tags": ["web", "eu"],
                "wave": 0,
            },
        )
        self.assertEqual(event["new"], new("web-1"))
        [after] = [c for c in hook_calls(run, "afterHost") if c["host"] == "web-1"]
        self.assertEqual(after["input"]["outcome"]["outcome"], "done")
        [end] = hook_calls(run, "afterRun")
        self.assertIsNone(end["input"]["host"])
        self.assertEqual(end["input"]["outcome"]["exit"], 0)

        run_dirs = {c["env"]["BELAY_RUN_DIR"] for c in hook_calls(run)}
        self.assertEqual(len(run_dirs), 1)
        self.assertTrue(
            all(c["run_dir_exists"] and c["session_open"] for c in hook_calls(run))
        )
        self.assertFalse(os.path.exists(run_dirs.pop()))
        self.assertIn("[10-a] 10-a at beforeRun", run.err)
        self.assertIn("[10-a] 10-a says hello on stderr", run.err)

    def test_polls_until_the_trial_awaits_its_confirm(self):
        fixture = deploying(
            canary=engine(
                "canary", statuses=["activating", "checking", "awaiting-confirm"]
            )
        )
        run = belay("deploy", "canary", fixture=fixture)
        self.assertEqual(run.code, 0, run.err)
        # Three polls, then the time left is read again right before the confirm.
        self.assertEqual(len(engine_calls(run, "status")), 4)
        self.assertEqual(len(engine_calls(run, "confirm")), 1)

    def test_an_unconfirmed_system_is_driven_like_a_trial(self):
        fake = engine("canary")
        fake["start"] = answer(
            0, result="unconfirmed", trial=trial("canary", "checking")
        )
        run = belay("deploy", "canary", fixture=deploying(canary=fake))
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(len(engine_calls(run, "confirm")), 1)

    def test_an_unchanged_host_is_done_without_a_trial(self):
        fake = engine(
            "canary", start=answer(0, result="unchanged", running=new("canary"))
        )
        run = belay("deploy", "canary", fixture=deploying(canary=fake))
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(engine_calls(run, "confirm"), [])
        self.assertEqual(summary(run)["canary"][2], "unchanged")

    def test_a_busy_host_is_refused(self):
        fake = engine(
            "canary",
            start={
                "exit": 3,
                "report": {
                    **answer(3, result="busy")["report"],
                    "refusal": {"reason": "busy", "output": "belay-rollback-x.timer"},
                },
            },
        )
        run = belay("deploy", "canary", fixture=deploying(canary=fake))
        self.assertEqual(run.code, 3, run.err)
        self.assertIn("busy", run.out + run.err)
        self.assertEqual(engine_calls(run, "confirm"), [])

    def test_needs_reboot_stages_with_goal_boot(self):
        fake = engine(
            "canary",
            start=[
                answer(
                    100,
                    result="needs-reboot",
                    refusal={"reason": "init-interface", "output": "x"},
                ),
                staged_for_boot("canary"),
            ],
        )
        run = belay(
            "deploy", "canary", "--restart", "never", fixture=deploying(canary=fake)
        )
        starts = engine_calls(run, "start")
        self.assertEqual(len(starts), 2)
        self.assertEqual(starts[1][2][starts[1][2].index("--goal") + 1], "boot")
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(summary(run)["canary"][3], "needed")
        self.assertEqual(engine_calls(run, "confirm"), [])

    def test_a_trial_that_needs_a_reboot_is_staged_for_the_next_boot(self):
        kept_for_boot = answer(
            100,
            trial=trial("canary", "rolled-back", seconds_left=None),
            refusal={"reason": "init-interface", "output": "staged for the next boot"},
            **staged_fields("canary"),
        )
        fake = engine("canary", statuses=(kept_for_boot,))
        run = belay(
            "deploy", "canary", "--restart", "never", fixture=deploying(canary=fake)
        )
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(summary(run)["canary"][3], "needed")
        self.assertEqual(engine_calls(run, "confirm"), [])

    def test_goal_boot_owes_the_restart_the_engine_reports(self):
        fake = engine(
            "canary",
            start=answer(
                0,
                boot_default=new("canary"),
                restart={"needed": True, "reasons": [{"kind": "not-activated"}]},
            ),
        )
        run = belay(
            "deploy", "canary", "--goal", "boot", fixture=deploying(canary=fake)
        )
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(summary(run)["canary"][3], "needed")
        self.assertIn("restart needed (the next system never ran)", run.out)


def staged_fields(host):
    """What the engine reports once `host`'s new system is staged for the next boot."""
    return {
        "boot": {
            "protection": "oneshot",
            "resolved_from": "auto",
            "staged": new(host),
            "armed": True,
        },
        "restart": {"needed": True, "reasons": [{"kind": "init-interface"}]},
    }


def staged_for_boot(host):
    return answer(0, **staged_fields(host))


class Hooks(unittest.TestCase):
    def test_before_run_failure_refuses_the_run(self):
        run = belay(
            "deploy",
            "--all",
            fixture=deploying(),
            settings=settings(beforeRun={"10": hook("gate", "--fail", "beforeRun")}),
        )
        self.assertEqual(run.code, 3, run.err)
        self.assertEqual(run.ssh(), [])
        self.assertIn("gate", run.err)

    def test_before_build_failure_refuses_the_host_and_stops_later_waves(self):
        chosen = settings(
            beforeBuild={"10": hook("enroll", "--fail", "beforeBuild:web-1")}
        )
        run = belay("deploy", "--all", fixture=deploying(), settings=chosen)
        self.assertEqual(run.code, 3, run.err)
        rows = summary(run)
        self.assertEqual(rows["web-1"][2], "refused")
        self.assertEqual(rows["gw"][2], "skipped")
        self.assertEqual(rows["web-2"][2], "kept")
        [toplevels] = [a for a in run.nix("eval") if "drvPath" in a[-1]]
        self.assertNotIn('"web-1"', toplevels[-1])
        self.assertEqual(
            [a for a, *_ in engine_calls(run, "start")], ["canary", "web-2"]
        )
        run = belay(
            "deploy", "--all", "--keep-going", fixture=deploying(), settings=chosen
        )
        self.assertEqual(run.code, 3, run.err)
        self.assertEqual(summary(run)["gw"][2], "kept")

    def test_before_activate_failure_refuses_the_host(self):
        chosen = settings(
            beforeActivate={"10": hook("snap", "--fail", "beforeActivate:canary")}
        )
        run = belay("deploy", "--all", fixture=deploying(), settings=chosen)
        self.assertEqual(run.code, 3, run.err)
        self.assertEqual(engine_calls(run, "start"), [])
        self.assertEqual(summary(run)["canary"][2], "refused")
        self.assertEqual(summary(run)["web-1"][2], "skipped")

    def test_hooks_of_hosts_driven_in_parallel_run_one_at_a_time(self):
        chosen = settings(beforeActivate={"10": hook("slow", "--sleep", "1")})
        run = belay(
            "deploy",
            "web-1",
            "web-2",
            "--parallel",
            "2",
            fixture=deploying(),
            settings=chosen,
        )
        self.assertEqual(run.code, 0, run.err)
        first, second = sorted(
            hook_calls(run, "beforeActivate"), key=lambda call: call["started"]
        )
        self.assertNotEqual(first["host"], second["host"])
        self.assertLessEqual(first["ended"], second["started"])

    def test_after_hooks_only_warn(self):
        chosen = settings(
            afterHost={"10": hook("note", "--fail", "afterHost")},
            afterRun={"10": hook("remind", "--fail", "afterRun")},
        )
        run = belay("deploy", "canary", "web-1", fixture=deploying(), settings=chosen)
        self.assertEqual(run.code, 0, run.err)
        self.assertIn("note", run.err)
        self.assertIn("remind", run.err)
        self.assertEqual(len(engine_calls(run, "confirm")), 2)


class Session(unittest.TestCase):
    def test_exec_sudo_from_a_hook_goes_through_the_session(self):
        chosen = settings(
            beforeRun={"10": hook("early", "--exec", "beforeRun:web-1")},
            beforeActivate={"10": hook("snap", "--exec", "beforeActivate:web-1")},
            afterRun={"10": hook("late", "--exec", "afterRun:web-1")},
        )
        run = belay("deploy", "web-1", "web-2", fixture=deploying(), settings=chosen)
        self.assertEqual(run.code, 0, run.err)
        [snap] = [c for c in hook_calls(run, "beforeActivate") if c["host"] == "web-1"]
        [execed] = snap["exec"]
        self.assertEqual(execed, {"code": 0, "stdout": "from-snap\n", "stderr": ""})
        # The spec execs on web-1 from both hosts' beforeActivate: web-1's password stays
        # until its afterHost, after the whole wave.
        remotes = [c for c in run.ssh() if c["command"][-2:] == ["echo", "from-snap"]]
        self.assertEqual(len(remotes), 2)
        for remote in remotes:
            self.assertEqual(remote["address"], "web-1")
            self.assertEqual(
                remote["command"][:7],
                ["sudo", "-k", "--prompt=", "--stdin", "--", "env", "--"],
            )
            self.assertEqual(remote["stdin"], "pw-web-1\n")
            self.assertNotIn("BELAY_SESSION", remote["env"])
        self.assertEqual(len(run.nix("eval")), 2)

        [early] = hook_calls(run, "beforeRun")
        self.assertEqual(early["exec"][0]["code"], 3)
        self.assertIn("not available", early["exec"][0]["stderr"])
        [late] = hook_calls(run, "afterRun")
        self.assertEqual(late["exec"][0]["code"], 3)
        self.assertIn("afterHost", late["exec"][0]["stderr"])

        for call in hook_calls(run):
            self.assertNotIn("pw-web-1", json.dumps(call))
            self.assertNotIn("pw-web-2", json.dumps(call))
        for call in run.calls:
            self.assertNotIn("pw-web-1", json.dumps(call.get("argv")))
            self.assertNotIn("pw-web-1", json.dumps(call.get("env")))

    def test_execs_started_at_once_from_one_hook_get_their_own_answers(self):
        chosen = settings(
            beforeActivate={
                "10": hook("many", "--exec-many", "4", "beforeActivate:web-1")
            }
        )
        run = belay("deploy", "web-1", fixture=deploying(), settings=chosen)
        self.assertEqual(run.code, 0, run.err)
        [many] = hook_calls(run, "beforeActivate")
        self.assertEqual(
            many["exec"],
            [{"code": 0, "stdout": f"from-many-{n}\n", "stderr": ""} for n in range(4)],
        )


WARNING_CHECK = {
    "name": "router",
    "unit": "router-health.service",
    "state": "passed",
    "message": "warning: the smart devices' Wi-Fi is down",
}
STUCK_CHECK = {
    "name": "router",
    "unit": "router-health.service",
    "state": "pending",
    "message": "no IPv4 address on wan",
}


class CheckMessages(unittest.TestCase):
    def test_a_kept_trial_shows_what_its_checks_said(self):
        fake = engine(
            "web-1",
            statuses=[
                answer(
                    75, trial=trial("web-1", "awaiting-confirm", checks=[WARNING_CHECK])
                )
            ],
        )
        run = belay("deploy", "web-1", fixture=deploying(web_1=fake))
        self.assertEqual(run.code, 0, run.err)
        self.assertIn(
            "web-1: check router: warning: the smart devices' Wi-Fi is down", run.err
        )

    def test_a_rollback_names_the_check_that_never_passed_and_why(self):
        rollback = {"clean": True, "exit": 0, "failed_units": []}
        fake = engine(
            "web-1",
            statuses=[
                answer(75, trial=trial("web-1", "checking", checks=[STUCK_CHECK])),
                answer(
                    1,
                    trial=trial(
                        "web-1", "rolled-back", seconds_left=None, rollback=rollback
                    ),
                ),
            ],
        )
        run = belay("deploy", "web-1", fixture=deploying(web_1=fake))
        self.assertEqual(run.code, 1, run.err)
        self.assertIn("router: no IPv4 address on wan", run.out + run.err)


class Waves(unittest.TestCase):
    def test_a_failing_outside_in_check_leaves_the_rollback_to_the_host(self):
        failing = engine(
            "web-1",
            statuses=[
                answer(75, trial=trial("web-1", "awaiting-confirm", seconds_left=45)),
                answer(75, trial=trial("web-1", "awaiting-confirm", seconds_left=31)),
                answer(75, trial=trial("web-1", "awaiting-confirm", seconds_left=20)),
                {
                    **answer(
                        1,
                        trial=trial(
                            "web-1",
                            "rolled-back",
                            seconds_left=None,
                            rollback={"clean": True, "exit": 0, "failed_units": []},
                        ),
                    )
                },
            ],
        )
        env = {"STUB_CHECK_FAIL": "web-1"}
        run = belay(
            "deploy",
            "--all",
            inventory=CHECKED,
            fixture=deploying(web_1=failing),
            env=env,
        )
        self.assertEqual(run.code, 1, run.err)
        self.assertEqual(
            [a for a, *_ in engine_calls(run, "confirm")], ["canary", "web-2"]
        )
        self.assertEqual(engine_calls(run, "rollback"), [])
        self.assertNotIn(
            "gw.tail.example.net", [a for a, *_ in engine_calls(run, "start")]
        )
        rows = summary(run)
        self.assertEqual(rows["web-1"][2], "rolled-back")
        self.assertEqual(rows["web-1"][4:], ["old", "old"])
        self.assertEqual(rows["gw"][2], "skipped")
        self.assertIn("does not answer from outside", run.err)
        self.assertIn("belay status web-1", run.out)
        self.assertGreaterEqual(
            len([c for c in run.calls if c["program"] == "check"]), 2
        )

        run = belay(
            "deploy",
            "--all",
            "--keep-going",
            inventory=CHECKED,
            fixture=deploying(web_1=failing),
            env=env,
        )
        self.assertEqual(run.code, 1, run.err)
        self.assertEqual(summary(run)["gw"][2], "kept")

    def test_parallel_drives_hosts_of_a_wave_together(self):
        slow = {
            h: engine(h, statuses=["activating", "awaiting-confirm"])
            for h in ["web-1", "web-2"]
        }
        fixture = deploying(web_1=slow["web-1"], web_2=slow["web-2"])
        one = belay("deploy", "web-1", "web-2", fixture=fixture)
        self.assertEqual(one.code, 0, one.err)
        self.assertLess(
            index_of(one, is_engine("confirm", "web-1")),
            index_of(one, is_engine("start", "web-2")),
        )
        two = belay("deploy", "web-1", "web-2", "--parallel", "2", fixture=fixture)
        self.assertEqual(two.code, 0, two.err)
        self.assertLess(
            index_of(two, is_engine("start", "web-2")),
            index_of(two, is_engine("confirm", "web-1")),
        )


class Confirm(unittest.TestCase):
    def test_a_confirm_that_kept_the_system_running_only_needs_a_human(self):
        not_default = "canary runs but is not the boot default: the loader disagrees"
        fake = engine(
            "canary",
            # The connection breaks during the confirm; polling finds it confirmed.
            confirm={"exit": 255, "stderr": "Connection reset by peer"},
        )
        fake["status"]["confirm"] = [
            answer(
                4,
                trial=trial(
                    "canary",
                    "confirmed",
                    seconds_left=None,
                    confirm_exit=4,
                    message=not_default,
                ),
            )
        ]
        run = belay("deploy", "canary", fixture=deploying(canary=fake))
        self.assertEqual(run.code, 4, run.err)
        self.assertEqual(summary(run)["canary"][2], "needs-human")
        self.assertIn("not the boot default", run.out)

    def test_no_confirm_once_the_timer_ran_low_during_the_proofs(self):
        def awaiting(left):
            return answer(
                75, trial=trial("canary", "awaiting-confirm", seconds_left=left)
            )

        fake = engine(
            "canary",
            statuses=[
                awaiting(45),
                # Read again right before the confirm, after the fresh login.
                awaiting(20),
                awaiting(20),
                rolled_back_cleanly("canary"),
            ],
        )
        run = belay("deploy", "canary", fixture=deploying(canary=fake))
        self.assertEqual(engine_calls(run, "confirm"), [])
        self.assertEqual(run.code, 1, run.err)
        self.assertIn("less than 30 s", run.err)


def rolled_back_cleanly(host):
    rollback = {"clean": True, "exit": 0, "failed_units": []}
    return answer(
        1, trial=trial(host, "rolled-back", seconds_left=None, rollback=rollback)
    )


class Interrupt(unittest.TestCase):
    def test_an_interrupt_rolls_back_trials_in_flight(self):
        fake = engine("canary", statuses=["activating"])
        with prepared(fixture=deploying(canary=fake)) as (environment, log):
            process = subprocess.Popen(
                [BELAY, "deploy", "canary"],
                env=environment,
                cwd=repository(log),
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            deadline = time.monotonic() + 60
            while not any(is_engine("status")(c) for c in calls_in(log)):
                self.assertLess(time.monotonic(), deadline)
                time.sleep(0.1)
            process.send_signal(signal.SIGINT)
            out, err = process.communicate(timeout=60)
            calls = calls_in(log)
        self.assertEqual(process.returncode, 130, err)
        self.assertTrue(any(is_engine("rollback", "canary")(c) for c in calls), err)
        self.assertIn("canary", out + err)
        self.assertIn("/nix/store/r", out + err)

    def test_ctrl_c_in_the_terminal_lets_start_answer_then_rolls_back(self):
        started = answer(0, result="started", trial=trial("canary", "activating"))
        fake = engine("canary", start={**started, "delay": 3})
        with prepared(fixture=deploying(canary=fake)) as (environment, log):
            # Its own process group, as a terminal's foreground job.
            process = subprocess.Popen(
                [BELAY, "deploy", "canary"],
                env=environment,
                cwd=repository(log),
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                start_new_session=True,
            )
            deadline = time.monotonic() + 60
            while not any(is_engine("start")(c) for c in calls_in(log)):
                self.assertLess(time.monotonic(), deadline)
                time.sleep(0.1)
            # The terminal's Ctrl-C reaches every process of the foreground group.
            os.killpg(process.pid, signal.SIGINT)
            _out, err = process.communicate(timeout=60)
            calls = calls_in(log)
        self.assertEqual(process.returncode, 130, err)
        self.assertTrue(any(is_engine("rollback", "canary")(c) for c in calls), err)


class Passwords(unittest.TestCase):
    def test_one_password_command_run_for_the_whole_deploy(self):
        run = belay("deploy", "--all", fixture=deploying(), settings=settings())
        self.assertEqual(run.code, 0, run.err)
        [pw] = [c for c in run.calls if c["program"] == "pw"]
        self.assertEqual(pw["stdin"], "web-1\nweb-2\n")
        for call in run.calls:
            for secret in ["pw-web-1", "pw-web-2"]:
                self.assertNotIn(secret, json.dumps(call.get("argv")))
                self.assertNotIn(secret, json.dumps(call.get("env")))
        for address in ["web-1", "web-2"]:
            inputs = {
                c["stdin"].split("\n")[0]
                for c in run.ssh()
                if c["address"] == address and c["command"][:4] == STDIN_SUDO
            }
            self.assertEqual(inputs, {f"pw-{address}"})
        for call in run.ssh():
            if call["command"][:4] != STDIN_SUDO:
                self.assertNotIn("pw-web", call["stdin"])

    def test_non_interactive_refuses_a_missing_password(self):
        run = belay(
            "--non-interactive",
            "deploy",
            "--all",
            fixture=deploying(),
            settings=settings(),
            env={"STUB_PW_MISSING": "web-2"},
        )
        self.assertEqual(run.code, 3, run.err)
        self.assertIn("web-2", run.err)
        self.assertEqual(engine_calls(run, "start"), [])
        self.assertEqual(run.nix("copy"), [])


class Json(unittest.TestCase):
    def test_host_lines_then_a_summary(self):
        run = belay(
            "deploy", "--all", "--json", fixture=deploying(), settings=settings()
        )
        self.assertEqual(run.code, 0, run.err)
        lines = [json.loads(line) for line in run.out.splitlines()]
        self.assertEqual([line["type"] for line in lines], ["host"] * 4 + ["summary"])
        self.assertEqual([line["host"] for line in lines[:4]], ALL)
        self.assertEqual(lines[-1]["exit"], 0)
        self.assertEqual(lines[0]["new"], TOPLEVELS["canary"]["out"])


if __name__ == "__main__":
    unittest.main()
