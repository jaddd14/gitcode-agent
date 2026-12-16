#!/usr/bin/env python3
"""SIGTERM must stop a foreground shell and save an honest, resumable tool batch."""
import fcntl
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import pty
import select
import signal
import struct
import tempfile
import termios
import threading
import time


def sse(calls=(), answer=None):
    events = [{"type": "message_start", "message": {}}]
    contents = [
        {"type": "tool_use", "id": name, "name": "Bash", "input": {"command": command}}
        for name, command in calls
    ]
    if answer is not None:
        contents.append({"type": "text", "text": ""})
    for i, block in enumerate(contents):
        events.append({"type": "content_block_start", "index": i, "content_block": block})
        if block["type"] == "text":
            events.append({"type": "content_block_delta", "index": i,
                           "delta": {"type": "text_delta", "text": answer}})
        events.append({"type": "content_block_stop", "index": i})
    events.extend([
        {"type": "message_delta", "delta": {"stop_reason": "tool_use" if calls else "end_turn"}},
        {"type": "message_stop"},
    ])
    return "".join("data: " + json.dumps(event) + "\n\n" for event in events).encode()


class Terminal:
    def __init__(self, argv, env, project):
        self.raw = bytearray()
        self.pid, self.master = pty.fork()
        if self.pid == 0:
            os.chdir(project)
            os.kill(os.getpid(), signal.SIGSTOP)
            os.execve(argv[0], argv, env)
        os.waitpid(self.pid, os.WUNTRACED)
        fcntl.ioctl(self.master, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 110, 0, 0))
        os.kill(self.pid, signal.SIGCONT)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        if self.pid is not None:
            try:
                os.kill(self.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            os.waitpid(self.pid, 0)
        os.close(self.master)

    def until(self, predicate, timeout=8):
        limit = time.monotonic() + timeout
        while time.monotonic() < limit:
            if predicate():
                return
            if select.select([self.master], [], [], 0.02)[0]:
                try:
                    data = os.read(self.master, 65536)
                except OSError:
                    break
                if not data:
                    break
                self.raw.extend(data)
        assert predicate(), self.raw[-2400:]

    def stop(self):
        os.kill(self.pid, signal.SIGTERM)
        limit = time.monotonic() + 6
        while time.monotonic() < limit:
            pid, status = os.waitpid(self.pid, os.WNOHANG)
            if pid:
                self.pid = None
                assert os.WIFSIGNALED(status) and os.WTERMSIG(status) == signal.SIGTERM, status
                return
            time.sleep(0.02)
        raise AssertionError("GitCode did not complete its SIGTERM shutdown")


def main():
    binary = Path(os.environ["GITCODE_TEST_BINARY"]).resolve(strict=True)
    requests = []
    first = "printf 'first\\n' >> first.marker; printf 'FIRST_TOOL_OUTPUT\\n'"
    second = "printf 'started\\n' >> second.marker; sleep 2.0; printf 'done\\n' >> second.marker"

    class Fixture(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            assert self.path == "/v1/messages" and self.headers["x-api-key"] == "fixture-only"
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            requests.append(body)
            payload = (
                sse(calls=[("first", first), ("second", second)])
                if len(requests) == 1
                else sse(answer="Fixture recovery verified")
            )
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

    with tempfile.TemporaryDirectory(prefix="gitcode-sigterm-") as root:
        # macOS can spell the temporary directory through /var -> /private/var.
        root = str(Path(root).resolve())
        home, project = [Path(root) / name for name in ("home", "project")]
        home.mkdir(mode=0o700)
        project.mkdir()
        env = dict(
            PATH=os.environ["PATH"], HOME=str(home), USERPROFILE=str(home), TMPDIR=root,
            LANG="C.UTF-8", TERM="xterm-256color", NO_COLOR="1", GIT_CONFIG_NOSYSTEM="1",
            GIT_CONFIG_GLOBAL="/dev/null", ANTHROPIC_API_KEY="fixture-only",
            GITCODE_AUTO_TITLE="0", GITCODE_TMUX_MANAGED="1", GITCODE_TMUX_SOURCE_TERM="xterm-256color", NO_PROXY="127.0.0.1",
        )
        with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as provider:
            threading.Thread(target=provider.serve_forever, daemon=True).start()
            args = [str(binary), "--no-intro", "--base-url", f"http://127.0.0.1:{provider.server_port}",
                    "--model", "fixture", "--dangerously-skip-permissions"]
            first_marker = project / "first.marker"
            second_marker = project / "second.marker"
            try:
                with Terminal(args, env, project) as terminal:
                    terminal.until(lambda: b"Ask or / for commands" in terminal.raw)
                    os.write(terminal.master, b"Read the local fixture settings.\r")
                    terminal.until(second_marker.exists)
                    started = time.monotonic()
                    assert first_marker.read_text() == "first\n"
                    terminal.stop()
                    assert termios.tcgetattr(terminal.master)[3] & termios.ICANON, "TTY left raw"
                assert len(requests) == 1, "shutdown made a model request"
                with Terminal(args + ["--continue"], env, project) as terminal:
                    terminal.until(lambda: b"GitCode was asked to shut down" in terminal.raw)
                    terminal.until(lambda: b"Ask or / for commands" in terminal.raw)
                    assert len(requests) == 1, "reopening replayed the interrupted turn"
                    os.write(terminal.master, b"Report the prior fixture outcome only.\r")
                    terminal.until(lambda: b"Fixture recovery verified" in terminal.raw)
                    terminal.stop()
                assert len(requests) == 2
                results = [part for message in requests[1]["messages"] if isinstance(message["content"], list)
                           for part in message["content"] if part.get("type") == "tool_result"]
                assert [item["tool_use_id"] for item in results] == ["first", "second"], results
                assert "FIRST_TOOL_OUTPUT" in str(results[0]["content"]) and not results[0].get("is_error"), results
                assert results[1]["is_error"] and "may have partially completed" in str(results[1]["content"]), results
                time.sleep(max(0.0, started + 2.15 - time.monotonic()))
                assert first_marker.read_text() == "first\n", "first command ran again"
                assert second_marker.read_text() == "started\n", "foreground child survived or ran again"
                print("SIGTERM restored terminal, stopped shell, and saved completed and uncertain results")
            finally:
                provider.shutdown()


if __name__ == "__main__":
    main()
