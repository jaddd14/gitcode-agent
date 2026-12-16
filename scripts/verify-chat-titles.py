#!/usr/bin/env python3
"""Exercise the Linux TUI and /resume with an isolated, loopback-only provider."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import runpy
import tempfile
import threading
import time

fixture = runpy.run_path(Path(__file__).with_name("verify-sigterm.py"))
Terminal, sse = fixture["Terminal"], fixture["sse"]
GREETING = "привет как твои дела что делаешь?"
RU_TASK = "Исправь повторные HTTP-запросы при таймауте прокси.\nСейчас клиент повторяет уже частично завершённый вызов."
RU_TITLE = "Повтор HTTP-запросов при таймауте"
CSV_TASK = "Исправь чтение CSV: импорт ломается на заголовках в кавычках."
CSV_TITLE = "Кавычки в заголовках CSV"
EN_TASK = "Add retry for PostgreSQL connection timeouts.\nDo not repeat a completed transaction."
EN_TITLE = "Retry PostgreSQL connections after a timeout"
MANUAL = "Database release checklist"
ANSWER = "Example response ready."
PENDING = "New chat"
ANSI = re.compile(rb"\x1b\[[0-?]*[ -/]*[@-~]")


def run(binary, scenario):
    start_title = [threading.Event(), threading.Event()]
    release_title = [threading.Event(), threading.Event()]
    title_sent = [threading.Event(), threading.Event()]
    requests = []
    parallel = []

    class Fixture(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            self.send_error(404)

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            raw = [message for message in body["messages"] if message["role"] == "user"][-1]["content"][0]["text"]
            is_title = "natural chat title" in str(body.get("system"))
            inner = raw.partition("<session>\n")[2].partition("\n</session>")[0]
            prompt = inner.removeprefix(f"{GREETING}\n\n") if is_title else raw
            stage = int(prompt != GREETING)
            requests.append((is_title, prompt, body))
            schema = body.get("output_config", {}).get("format")
            if is_title:
                start_title[stage].set()
                if scenario == "compatibility" and len([1 for naming, *_ in requests if naming]) == 1:
                    payload = json.dumps({"error": {"message": "unknown field output_config.format"}}).encode()
                    self.send_response(400)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(payload)))
                    self.end_headers()
                    self.wfile.write(payload)
                    return
                release_title[stage].wait(4)
                if scenario in ("greeting", "saved_greeting", "malformed_first") and not stage:
                    generated = "Разговор о делах"
                elif scenario in ("greeting_then_russian", "greeting_then_csv"):
                    generated = RU_TITLE if prompt == RU_TASK else CSV_TITLE
                else:
                    generated = EN_TITLE
                malformed = (not stage and scenario in ("greeting_then_russian", "greeting_then_csv")) or scenario == "malformed_first" and not stage and sum(
                    title and sent == GREETING for title, sent, _ in requests
                ) == 1
                payload = sse(answer="missing JSON envelope" if malformed else (
                    generated if schema is None else json.dumps({"title": generated}, ensure_ascii=False)
                ))
            else:
                if scenario != "local" and (not stage or scenario not in ("saved_greeting", "malformed_first")):
                    parallel.append(start_title[stage].wait(2))
                payload = sse(answer=ANSWER)
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
            if is_title:
                title_sent[stage].set()

    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server, tempfile.TemporaryDirectory(prefix="gitcode-titles-") as temporary:
        base = f"http://127.0.0.1:{server.server_port}"
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            root = Path(temporary).resolve()
            home, project = root / "home", root / "project"
            home.mkdir(mode=0o700)
            project.mkdir()
            env = dict(HOME=str(home), TERM="xterm-256color", LANG="C.UTF-8",
                       PATH=os.environ.get("PATH", "/usr/bin:/bin"), GITCODE_BASE_URL=base,
                       GITCODE_TMUX_MANAGED="1", ANTHROPIC_API_KEY="fixture-only", GITCODE_TITLE_MODEL="fixture-small")
            if scenario == "local":
                env["GITCODE_AUTO_TITLE"] = "0"

            def title():
                paths = list((home / ".gitcode/sessions").glob("*/*.jsonl"))
                if not paths:
                    return None
                found = None
                committed = paths[0].read_text(encoding="utf-8").rpartition("\n")[0]
                for line in committed.splitlines():
                    row = json.loads(line)
                    automatic = row.get("auto_title")
                    if isinstance(automatic, list):
                        automatic = automatic[1]
                    found = automatic or row.get("metadata", {}).get("title") or found
                return found

            def assert_title_calls(prompt, count):
                titles = [body for is_title, received, body in requests if is_title and received == prompt]
                assert len(titles) == count, titles
                for body in titles:
                    assert body["model"] == "fixture-small" and not body.get("tools"), body
                    assert len(body["messages"]) == 1 and len(body["messages"][0]["content"]) == 1, body
                    expected = f"{GREETING}\n\n{prompt}" if scenario in ("greeting_then_russian", "greeting_then_csv") and prompt != GREETING else prompt
                    assert body["messages"][0]["content"][0]["text"].startswith(f"<session>\n{expected}\n</session>\n\n"), body
                if titles:
                    schema = titles[0]["output_config"]["format"]
                    assert schema["type"] == "json_schema" and schema["schema"]["required"] == ["title"], schema
                if count == 2 and scenario == "compatibility":
                    assert titles[0] == titles[1], titles
                if count == 2 and scenario == "malformed_first":
                    assert titles[0] == titles[1], titles

            argv = [str(binary), "--base-url", base, "--protocol", "anthropic", "--model", "fixture", "--no-intro"]
            with Terminal(argv, env, project) as term:
                def send(text):
                    start = len(term.raw)
                    os.write(term.master, b"\x1b[200~" + text.encode() + b"\x1b[201~\r")
                    term.until(lambda: ANSWER.encode() in ANSI.sub(b"", term.raw[start:]))

                def picker(expected):
                    start = len(term.raw)
                    os.write(term.master, b"/resume\r")
                    term.until(lambda: b"Resume chat" in ANSI.sub(b"", term.raw[start:])
                               and expected.encode() in ANSI.sub(b"", term.raw[start:]))
                    os.write(term.master, b"\x1b")
                    time.sleep(0.1)

                term.until(lambda: b"Ask or / for commands" in ANSI.sub(b"", term.raw))
                if scenario in ("greeting", "greeting_then_russian", "greeting_then_csv", "saved_greeting", "malformed_first"):
                    send(GREETING)
                    assert parallel == [True] and not release_title[0].is_set()
                    assert_title_calls(GREETING, 1)
                    picker(GREETING)
                    release_title[0].set()
                    term.until(title_sent[0].is_set)
                    if scenario == "greeting":
                        term.until(lambda: title() == "Разговор о делах")
                        picker("Разговор о делах")
                        return
                    if scenario in ("saved_greeting", "malformed_first"):
                        term.until(lambda: title() == "Разговор о делах")
                        assert_title_calls(GREETING, 2 if scenario == "malformed_first" else 1)
                        send(RU_TASK)
                        time.sleep(0.3)
                        assert_title_calls(RU_TASK, 0)
                        picker("Разговор о делах")
                        return
                    time.sleep(0.3)
                    assert_title_calls(GREETING, 2)
                    assert title() == PENDING

                prompt, target = {"greeting_then_russian": (RU_TASK, RU_TITLE), "greeting_then_csv": (CSV_TASK, CSV_TITLE)}.get(scenario, (EN_TASK, EN_TITLE))
                send(prompt)
                assert title() == PENDING, title()
                if scenario == "local":
                    time.sleep(0.25)
                    assert_title_calls(prompt, 0)
                    expected = PENDING
                else:
                    assert all(parallel) and not release_title[1].is_set()
                    count = 2 if scenario == "compatibility" else 1
                    term.until(lambda: sum(is_title and text == prompt for is_title, text, _ in requests) == count)
                    assert_title_calls(prompt, count)
                    expected = target
                    if scenario == "manual":
                        os.write(term.master, f"/rename {MANUAL}\r".encode())
                        term.until(lambda: title() == MANUAL)
                        expected = MANUAL
                    release_title[1].set()
                    term.until(title_sent[1].is_set)
                    if scenario in ("manual", "greeting_then_russian", "greeting_then_csv"):
                        time.sleep(0.3)
                term.until(lambda: title() == expected)
                picker(prompt.splitlines()[0] if scenario == "local" else expected)
                assert title() == expected
        finally:
            for gate in release_title:
                gate.set()
            server.shutdown()
            thread.join()


def main():
    binary = Path(os.environ["GITCODE_TEST_BINARY"]).resolve(strict=True)
    for scenario in ("greeting", "greeting_then_russian", "greeting_then_csv", "saved_greeting", "generated", "manual", "local", "compatibility", "malformed_first"):
        run(binary, scenario)
        print(f"PASS /resume title: {scenario}", flush=True)


if __name__ == "__main__":
    main()
