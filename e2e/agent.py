"""Runs in the desktop session of a user and executes what the tests ask for, as a terminal in that session would.

What counts as "in the session" matters: logind and polkit decide by it. A command over SSH is in another one.
"""

import json
import os
import socket
import subprocess
import sys

path = f"/tmp/agent-{os.environ['USER']}.sock"
if os.path.exists(path):
    os.unlink(path)
server = socket.socket(socket.AF_UNIX)
server.bind(path)
os.chmod(path, 0o600)
server.listen(16)
while True:
    client, _ = server.accept()
    if os.fork() == 0:
        file = client.makefile("rw")
        request = json.loads(file.readline())
        try:
            result = subprocess.run(["bash", "-c", request["command"]], stdin=subprocess.DEVNULL, capture_output=True,
                                    text=True, errors="replace", timeout=request["timeout"])
            answer = [result.returncode, result.stdout, result.stderr]
        except subprocess.TimeoutExpired:
            answer = [124, "", "timeout"]
        json.dump(answer, file)
        file.flush()
        sys.exit(0)
    client.close()
    try:
        while os.waitpid(-1, os.WNOHANG)[0]:
            pass
    except ChildProcessError:
        pass
