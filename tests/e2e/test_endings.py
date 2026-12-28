"""How a deploy words the end of a trial that its host rolled back."""

import unittest

from harness import answer, belay, deploying, engine, rolled_back, trial

WAITING = {"name": "api", "unit": "api.service", "state": "pending"}
CHECKING = answer(75, trial=trial("web-1", "checking", checks=[WAITING]))


class Causes(unittest.TestCase):
    def deploy(self, cause, message):
        """What belay says of a host whose check `api` had not passed."""
        ended = rolled_back("web-1", cause=cause, message=message, checks=[WAITING])
        fake = engine("web-1", statuses=[CHECKING, ended])
        run = belay("deploy", "web-1", fixture=deploying(web_1=fake))
        self.assertEqual(run.code, 1, run.err)
        return run.out

    def test_a_request_is_the_only_cause(self):
        # On the host, or by another belay.
        out = self.deploy("request", "units failed during the trial: a.service")
        self.assertIn("someone asked for it, for example with `belay rollback`", out)
        self.assertNotIn("check api did not pass", out)
        self.assertNotIn("units failed", out)

    def test_a_time_limit_is_named_with_the_checks(self):
        late = "the checks did not pass in time; units failed during the trial: api.service"
        out = self.deploy("time-limit", late)
        self.assertIn("check api did not pass", out)
        self.assertIn(late, out)

    def test_a_message_that_only_names_the_check_is_not_repeated(self):
        out = self.deploy("trial", "check api failed: 503")
        self.assertIn("check api did not pass", out)
        self.assertNotIn("check api failed", out)


if __name__ == "__main__":
    unittest.main()
