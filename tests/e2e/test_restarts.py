"""End-to-end tests of restarts: the one a deploy owes, decided by `restart.when` and
`--restart`, and `belay restart` of an owed one, against the stubs and a fake engine
(harness.py)."""

import json
import unittest

from harness import (
    answer,
    belay,
    deploying,
    ended,
    engine,
    engine_calls,
    inventory,
    new,
    on_terminal,
)

PROTECTED = {"protection": "oneshot", "resolved_from": "auto", "armed": True}


KERNEL = {
    "needed": True,
    "reasons": [{"kind": "kernel"}, {"kind": "unit", "name": "held.service"}],
}


class Deploy(unittest.TestCase):
    def test_an_owed_restart_is_reported_with_exit_0(self):
        fixture = deploying(
            web_1=engine(
                "web-1", restart=KERNEL, boot={"protection": "oneshot", "armed": True}
            )
        )
        for args in (["--restart", "never"], []):
            run = belay("deploy", "web-1", *args, fixture=fixture)
            self.assertEqual(run.code, 0, run.err)
            self.assertEqual(engine_calls(run, "restart"), [])
            self.assertEqual(ended(run)["web-1"].word, "restart needed")
            self.assertIn("kernel", run.out)

    def test_the_words_promise_only_what_the_boot_loader_can_do(self):
        def said(boot, **fake):
            fake = engine("web-1", restart=KERNEL, boot=boot, **fake)
            run = belay(
                "deploy", "web-1", "--restart", "never", fixture=deploying(web_1=fake)
            )
            self.assertEqual(run.code, 0, run.err)
            return run.out

        goes_back = "a failed boot goes back to the old system"
        idle = {"protection": "oneshot", "resolved_from": "auto", "armed": False}
        self.assertIn(goes_back, said({**idle, "armed": True, "staged": new("web-1")}))
        self.assertIn("that this host has booted before", said(idle))

        # A second deploy of the same system does not switch.
        same = answer(
            0, result="unchanged", running=new("web-1"), restart=KERNEL, boot=idle
        )
        self.assertNotIn("switched;", said(idle, start=same).partition("web-1: ")[2])

    def test_a_restart_the_engine_did_not_start_leaves_the_host_known(self):
        fake = engine("web-1", restart=KERNEL, boot=PROTECTED)
        fake["restart"] = {"exit": 4, "stderr": "not restarting: cannot arm"}
        run = belay(
            "deploy", "web-1", "--restart", "auto", fixture=deploying(web_1=fake)
        )
        self.assertEqual(run.code, 4, run.err)
        self.assertEqual(ended(run)["web-1"][2:4], ("new", "new"), run.out)
        self.assertNotIn("console", run.out)

    def test_auto_refuses_an_unprotected_restart(self):
        unprotected = {"protection": "none", "resolved_from": "auto", "armed": False}
        # Another tool installed the kernel, so belay finds the system unchanged.
        why = "this restart is not protected yet: belay did not stage /s"
        unstaged = answer(
            0,
            result="unchanged",
            running=new("web-1"),
            restart=KERNEL,
            boot={**unprotected, "warnings": [why]},
        )
        for fake, reason in (
            (
                engine("web-1", restart=KERNEL, boot=unprotected),
                "resolved to none",
            ),
            ({**engine("web-1"), "start": unstaged}, why),
        ):
            run = belay(
                "deploy", "web-1", "--restart", "auto", fixture=deploying(web_1=fake)
            )
            self.assertEqual(run.code, 0, run.err)
            self.assertEqual(engine_calls(run, "restart"), [])
            self.assertEqual(ended(run)["web-1"].word, "restart needed")
            self.assertIn(reason, run.out)

    def test_auto_restarts_a_protected_host_and_waits_for_the_boot_check(self):
        protected = {"protection": "oneshot", "resolved_from": "auto", "armed": True}
        fake = engine("web-1", restart=KERNEL, boot=protected)
        fake["restart"] = answer(0, boot=protected)
        fake["status"]["restart"] = [
            answer(0, boot_id="b", running=new("web-1")),
            answer(
                0,
                boot_id="b2",
                running=new("web-1"),
                booted=new("web-1"),
                boot_check={"state": "pending"},
            ),
            answer(
                0,
                boot_id="b2",
                running=new("web-1"),
                booted=new("web-1"),
                boot_default=new("web-1"),
                boot_check={"state": "passed"},
            ),
        ]
        run = belay(
            "deploy", "web-1", "--restart", "auto", fixture=deploying(web_1=fake)
        )
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(len(engine_calls(run, "restart")), 1)
        self.assertEqual(ended(run)["web-1"].said, "restarted")

    def test_a_restart_that_fell_back_to_the_old_system_needs_a_human(self):
        protected = {"protection": "oneshot", "resolved_from": "auto", "armed": True}
        fake = engine("web-1", restart=KERNEL, boot=protected)
        fake["restart"] = answer(0, boot=protected)
        # The new kernel failed and the host fell back; the old system's own check passes.
        fake["status"]["restart"] = [
            answer(
                0,
                boot_id="b3",
                running="/nix/store/r",
                booted="/nix/store/r",
                boot_check={"state": "passed"},
            ),
        ]
        run = belay(
            "deploy", "web-1", "--restart", "auto", fixture=deploying(web_1=fake)
        )
        self.assertEqual(run.code, 4, run.err)
        self.assertEqual(ended(run)["web-1"].word, "needs a human")
        self.assertIn("not the new system", run.out)

    def test_a_host_that_did_not_come_back_holds_its_waves_other_restarts(self):
        fakes = {}
        for host in ["web-1", "web-2"]:
            fake = engine(host, restart=KERNEL, boot=PROTECTED)
            fake["restart"] = answer(0, boot=PROTECTED)
            fake["status"]["restart"] = [answer(0, boot_id="b3")]
            fakes[host.replace("-", "_")] = fake
        run = belay("deploy", "@web", "--restart", "auto", fixture=deploying(**fakes))
        self.assertEqual(run.code, 4, run.err)
        self.assertEqual([a for a, *_ in engine_calls(run, "restart")], ["web-1"])
        self.assertEqual(ended(run)["web-2"].word, "restart needed")
        self.assertIn("web-1 did not come back", run.out)

    def test_an_explicit_none_is_restarted_by_auto(self):
        chosen = {"protection": "none", "armed": False}
        fake = engine("web-1", restart=KERNEL, boot=chosen)
        fake["restart"] = answer(0)
        fake["status"]["restart"] = [
            answer(
                0,
                boot_id="b2",
                running=new("web-1"),
                booted=new("web-1"),
                boot_check={"state": "passed"},
            ),
        ]
        run = belay(
            "deploy", "web-1", "--restart", "auto", fixture=deploying(web_1=fake)
        )
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(len(engine_calls(run, "restart")), 1)

    def test_a_restart_the_engine_cannot_do_is_reported(self):
        protected = {"protection": "oneshot", "armed": True}
        fake = engine("web-1", restart=KERNEL, boot=protected)
        fake["restart"] = {
            "exit": 2,
            "stderr": "belay-host: restart is not implemented yet",
        }
        run = belay(
            "deploy", "web-1", "--restart", "auto", fixture=deploying(web_1=fake)
        )
        self.assertEqual(run.code, 4, run.err)
        self.assertIn("not implemented", run.out + run.err)


class Command(unittest.TestCase):
    def test_restarts_an_owed_host_and_waits_for_the_boot_check(self):
        fixture = deploying()
        fixture["web-1"]["engine"] = answer(0, restart=KERNEL, boot=PROTECTED)
        fixture["web-1"]["trial"]["restart"] = answer(0, boot=PROTECTED)
        fixture["web-1"]["trial"]["status"]["restart"] = [
            {"exit": 255, "stderr": "Connection refused"},
            answer(0, boot_id="b2", boot_check={"state": "pending"}),
            answer(0, boot_id="b2", boot_check={"state": "passed"}),
        ]
        run = belay("restart", "web-1", fixture=fixture)
        self.assertEqual(run.code, 0, run.err)
        [(_, _, command, call)] = engine_calls(run, "restart")
        self.assertEqual(
            command, ["/run/current-system/bin/belay-host", "restart", "--json"]
        )
        self.assertEqual(call["stdin"], "pw-web-1\n")
        self.assertIn("web-1: restarted", run.out)

    def test_a_restart_owed_to_a_committed_default_expects_that_default(self):
        # A kernel change committed without protection: the default is the new system.
        unprotected = {"protection": "none", "armed": False}
        fixture = deploying()
        fixture["web-1"]["engine"] = answer(
            0, restart=KERNEL, boot=unprotected, boot_default=new("web-1")
        )
        fixture["web-1"]["trial"]["restart"] = answer(0, boot=unprotected)
        fixture["web-1"]["trial"]["status"]["restart"] = [
            answer(
                0,
                boot_id="b2",
                running=new("web-1"),
                booted=new("web-1"),
                boot_default=new("web-1"),
                boot_check={"state": "passed"},
            ),
        ]
        run = belay("restart", "web-1", fixture=fixture)
        self.assertEqual(run.code, 0, run.out + run.err)
        self.assertIn("web-1: restarted", run.out)

    def test_several_hosts_read_the_settings_once(self):
        fixture = deploying()
        for host in ["web-1", "web-2"]:
            fixture[host]["engine"] = answer(0)
        run = belay("restart", "web-1", "web-2", fixture=fixture)
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(len([a for a in run.settings_reads() if "eval" in a]), 1)

    def test_a_host_that_needs_a_human_leaves_the_next_ones_alone(self):
        def fixture():
            hosts = deploying()
            for host in ["canary", "web-1", "web-2"]:
                back = answer(
                    0,
                    boot_id="b2",
                    running=new(host),
                    booted=new(host),
                    boot_check={"state": "passed"},
                )
                hosts[host]["engine"] = answer(
                    0, restart=KERNEL, boot=PROTECTED, boot_default=new(host)
                )
                hosts[host]["trial"]["restart"] = answer(0, boot=PROTECTED)
                hosts[host]["trial"]["status"]["restart"] = [back]
            return hosts

        def restarted(run):
            return [address for address, *_ in engine_calls(run, "restart")]

        fell_back = fixture()
        fell_back["canary"]["trial"]["status"]["restart"] = [answer(0, boot_id="b2")]
        run = belay("restart", "canary", "web-*", "--json", fixture=fell_back)
        self.assertEqual(run.code, 4, run.err)
        self.assertEqual(restarted(run), ["canary"])
        lines = [json.loads(line) for line in run.out.splitlines()]
        self.assertEqual(
            [line["status"] for line in lines], ["needs-human", "skipped", "skipped"]
        )
        run = belay("restart", "--all", "--keep-going", fixture=fell_back)
        self.assertEqual(run.code, 4, run.err)
        self.assertEqual(restarted(run), ["canary", "web-1", "web-2"])

        # A later host that cannot be reached hides nothing about the ones before it.
        for first, code in [(fell_back, 4), (fixture(), 3)]:
            first["web-1"]["unreachable"] = True
            run = belay("restart", "canary", "web-*", "--keep-going", fixture=first)
            self.assertEqual(run.code, code, run.err)
            self.assertEqual(restarted(run), ["canary", "web-2"])
            self.assertIn("cannot reach web-1", run.out)

    def test_nothing_owed_restarts_nothing(self):
        fixture = deploying()
        fixture["web-1"]["engine"] = answer(0)
        run = belay("restart", "web-1", fixture=fixture)
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(engine_calls(run, "restart"), [])
        self.assertIn("no restart needed", run.out)


def owes(host, services=9, comes_back=True, **boot):
    """An engine whose new system owes a restart that goes back by itself, unless `boot` says otherwise."""
    boot = {**PROTECTED, "staged": new(host), **boot}
    units = [{"kind": "unit", "name": f"held{n}.service"} for n in range(services)]
    reasons = [{"kind": "kernel"}, *units, {"kind": "module-options"}]
    fake = engine(host, restart={"needed": True, "reasons": reasons}, boot=boot)
    fake["restart"] = answer(0, boot=boot)
    booted = new(host) if comes_back else "/nix/store/r"
    fake["status"]["restart"] = [
        answer(
            0,
            boot_id="b2",
            running=booted,
            booted=booted,
            boot_default=booted,
            boot_check={"state": "passed"},
        )
    ]
    return fake


class Question(unittest.TestCase):
    """`restart.when = "ask"` on a terminal. canary is in a wave before web-1 and web-2."""

    def deploy(self, *answers, message=None, waits=None, options=(), **engines):
        evaluated = inventory()
        if waits:
            evaluated[waits].update(optionalChecks=True, bootCheckTimeout=1)
        for host in ("canary", "web-2"):
            evaluated[host]["deploy"]["restart"]["when"] = "ask"
        evaluated["web-2"]["deploy"]["restart"]["message"] = message
        engines = {host.replace("_", "-"): fake for host, fake in engines.items()}
        fixture = deploying(**{h.replace("-", "_"): f for h, f in engines.items()})
        return on_terminal(
            "deploy",
            *engines,
            *options,
            answers=[(f"Restart {host} now?", f"{key}\n") for host, key in answers],
            fixture=fixture,
            inventory=evaluated,
        )

    def restarted(self, run):
        return [address for address, *_ in engine_calls(run, "restart")]

    def test_it_is_short_and_says_what_a_failed_boot_does(self):
        run = self.deploy(("web-1", "n"), web_1=owes("web-1"))
        self.assertEqual(run.code, 0, run.out)
        self.assertIn("▲ web-1 needs a restart", run.out)
        self.assertIn("changed    kernel, module options, 9 services", run.out)
        self.assertIn("a failed boot goes back to the old system", run.out)
        self.assertIn("Restart web-1 now? [y/N]", run.out)
        self.assertEqual(run.raw.count("\x07"), 1)
        self.assertNotIn("held0.service", run.out)
        self.assertEqual(self.restarted(run), [])
        run = self.deploy(("web-1", "y"), web_1=owes("web-1", services=1))
        self.assertIn("kernel, module options, unit held0.service", run.out)
        self.assertEqual(self.restarted(run), ["web-1"])

    def test_all_covers_the_later_hosts_that_go_back_by_themselves(self):
        run = self.deploy(("canary", "a"), canary=owes("canary"), web_1=owes("web-1"))
        self.assertEqual(run.code, 0, run.out)
        self.assertEqual(self.restarted(run), ["canary", "web-1"])
        self.assertIn("web-1 restarting without asking, as you chose", run.out)
        self.assertNotIn("Restart web-1 now?", run.out)

    def test_all_still_asks_where_a_restart_needs_a_look(self):
        unprotected = {"protection": "none", "armed": False}
        for later in (
            {"web_1": owes("web-1", **unprotected)},
            {"web_1": owes("web-1", armed=False)},
            {"web_1": owes("web-1", staged=None)},
        ):
            run = self.deploy(
                ("canary", "a"), ("web-1", "n"), canary=owes("canary"), **later
            )
            self.assertIn("Restart web-1 now?", run.out)
            self.assertEqual(self.restarted(run), ["canary"], run.out)
        run = self.deploy(
            ("canary", "a"),
            ("web-2", "n"),
            message="Unlock its disk at the console.",
            canary=owes("canary"),
            web_1=owes("web-1"),
            web_2=owes("web-2"),
        )
        self.assertIn("Unlock its disk at the console.", run.out)
        self.assertEqual(self.restarted(run), ["canary", "web-1"], run.out)

    def test_all_ends_when_a_restart_fails(self):
        run = self.deploy(
            ("canary", "a"),
            ("web-1", "n"),
            options=["--keep-going"],
            canary=owes("canary", comes_back=False),
            web_1=owes("web-1"),
        )
        self.assertEqual(run.code, 4, run.out)
        self.assertEqual(self.restarted(run), ["canary"])

    def test_all_ends_when_checks_stay_down(self):
        down = {"name": "samba", "unit": "s.service", "state": "pending"}
        canary = {**owes("canary"), "check": answer(75, checks=[down])}
        run = self.deploy(
            ("canary", "a"),
            ("web-1", "n"),
            waits="canary",
            canary=canary,
            web_1=owes("web-1"),
        )
        self.assertIn("not passing after 1s: samba", run.out)
        self.assertEqual(self.restarted(run), ["canary"], run.out)
        # Also between two hosts of one wave.
        run = self.deploy(
            ("web-1", "a"),
            ("web-2", "n"),
            waits="web-1",
            web_1={**owes("web-1"), "check": answer(75, checks=[down])},
            web_2=owes("web-2"),
        )
        self.assertEqual(self.restarted(run), ["web-1"], run.out)

    def test_all_is_offered_only_while_a_later_host_may_ask(self):
        run = self.deploy(
            ("canary", "n"),
            ("web-1", "a"),
            canary=owes("canary"),
            web_1=owes("web-1"),
        )
        self.assertIn("Restart canary now? [y]es, [N]o, [a]ll", run.out)
        self.assertIn("Restart web-1 now? [y/N]", run.out)
        self.assertEqual(self.restarted(run), [], run.out)
