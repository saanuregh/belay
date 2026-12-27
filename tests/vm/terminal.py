"""Runs a command on a pseudo-terminal of its own, inside the VM. The argument is JSON: `argv`, and
`steps`, each a regex to wait for and what to do then, after a `pause` in seconds: `send` text, send a `signal` to the command,
or `close` the terminal. Prints JSON: the exit `status`, or null for a closed terminal, and the
`output`."""

import json
import signal
import sys
import time

import pexpect

job = json.loads(sys.argv[1])
child = pexpect.spawn(
    job["argv"][0], job["argv"][1:], encoding="utf-8", timeout=120, dimensions=(50, 250)
)
output = ""
status = None
try:
    for step in job["steps"]:
        child.expect(step["wait"])
        output += child.before + child.after
        time.sleep(step.get("pause", 0))
        if "send" in step:
            child.send(step["send"])
        elif "signal" in step:
            child.kill(getattr(signal, step["signal"]))
        else:
            child.close(force=False)
            break
    else:
        child.expect(pexpect.EOF)
        output += child.before
        child.close()
        status = child.exitstatus if child.signalstatus is None else -child.signalstatus
except (pexpect.TIMEOUT, pexpect.EOF) as error:
    output += f"{child.before}\n[{type(error).__name__} at {step}]"
print(json.dumps({"status": status, "output": output}))
