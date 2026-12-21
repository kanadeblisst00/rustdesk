"""Opt-in Windows provider benchmark. Run with the process-check executable on an idle desktop."""
import ctypes as c
import json
import os
from pathlib import Path
import queue
import subprocess as sp
import threading
import sys
import time
import uuid

from test_uia_windows import FIXTURE


class LastInput(c.Structure):
    _fields_ = [("size", c.c_uint), ("ms", c.c_uint)]


def last_input():
    info = LastInput(8, 0)
    if not c.windll.user32.GetLastInputInfo(c.byref(info)):
        raise RuntimeError("Cannot confirm desktop availability")
    return info.ms


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


def measure(exe, provider, guard, hwnd):
    env = os.environ.copy()
    env.pop("RUSTDESK_MCP_UIA_PROVIDER", None)
    if provider == "powershell":
        env["RUSTDESK_MCP_UIA_PROVIDER"] = provider
    driver = sp.Popen([exe, "--uia-benchmark"], stdin=sp.PIPE, stdout=sp.PIPE,
                      creationflags=sp.CREATE_NO_WINDOW, env=env)
    metrics = {"trees_ms": [], "sequence_ms": [], "sequence_bytes": [],
               "batch_ms": [], "batch_bytes": []}
    responses = []

    def request(op, negative=False, **args):
        guard()
        query = {"protocol": "rustdesk-uia/1", "id": str(len(responses)),
                 "operation": op, **args}
        driver.stdin.write(json.dumps(query).encode() + b"\n")
        driver.stdin.flush()
        raw = driver.stdout.readline()
        guard()
        check(raw, "Driver disconnected")
        result = json.loads(raw)
        responses.append(len(raw.rstrip(b"\r\n")))
        check(b"SecretFixture" not in raw, "Password field exposed")
        if not negative:
            check("error" not in result, f"{provider} {op} {result.get('error')}")
        return result

    def tree():
        result = request("tree")
        check(int(result["active_window"]["handle"]) == hwnd, "Different observation root")
        check(not result["truncated"] and not result["unavailable_nodes"],
              f"Incomplete tree, unavailable={result['unavailable_nodes']}, nodes={len(result['elements'])}")
        items = result["elements"]
        check(any(e["password"] and not e["name"] and e["value"] is None for e in items),
              "Missing protected control")
        return {e["automation_id"]: e for e in items if e["automation_id"]}

    def elapsed(start):
        return round((time.perf_counter_ns() - start) / 1e6, 3)

    try:
        start = time.perf_counter_ns()
        items = tree()
        metrics["cold_ms"] = elapsed(start)
        metrics["tree_bytes"] = responses[-1]
        check("uia_edit" in items and "uia_button" in items and "uia_status" in items,
              f"Missing fixture automation IDs, {len(items)} named items")
        for _ in range(5):
            start = time.perf_counter_ns()
            tree()
            metrics["trees_ms"].append(elapsed(start))
        for i in range(5):
            value = f"trial{i}"
            first = len(responses)
            start = time.perf_counter_ns()
            edit = tree()["uia_edit"]
            check(request("set_value", element=edit, value=value)["acknowledged"], "SetValue")
            updated = tree()
            check(updated["uia_edit"]["value"] == value, "Value assertion")
            check(request("invoke", element=updated["uia_button"])["acknowledged"], "Invoke")
            check(tree()["uia_status"]["name"] == "Saved " + value, "Status assertion")
            metrics["sequence_ms"].append(elapsed(start))
            metrics["sequence_bytes"].append(sum(responses[first:]))
        forged = dict(items["uia_button"], name="obsolete")
        check("STALE_TARGET" in request("invoke", True, element=forged).get("error", ""),
              "Stale selector accepted")
        if provider == "native":
            for i in range(5):
                value = f"trial{i}"
                steps = [{"name": "set_ui_value", "automation_id": "uia_edit", "value": value},
                         {"name": "assert_ui", "automation_id": "uia_edit", "expected_value": value},
                         {"name": "click_text", "text": "Click me"},
                         {"name": "wait_uia", "automation_id": "uia_status", "text": "Saved " + value}]
                start = time.perf_counter_ns()
                result = request("run_ui_steps", element={"steps": steps})
                metrics["batch_ms"].append(elapsed(start))
                metrics["batch_bytes"].append(responses[-1])
                check(len(result["completed"]) == 4, "Missing steps")
                check(tree()["uia_status"]["name"] == "Saved " + value, "Independent observation")
            fail = request("run_ui_steps", True, element={"steps": [
                {"name": "find_ui_element", "automation_id": "uia_edit"},
                {"name": "assert_ui", "text": "missing"},
                {"name": "click_text", "text": "Enable test"}]})
            check(fail["failed_index"] == 1 and len(fail["completed"]) == 1 and
                  tree()["uia_toggle"]["toggle_state"] == "Off", "Did not stop at failed step")
        return metrics
    except Exception:
        print(json.dumps({provider + "_partial": metrics}), flush=True)
        raise
    finally:
        driver.stdin.close()
        driver.wait(timeout=12)
        check(driver.returncode == 0, "Driver exited abnormally")


def benchmark(exe):
    user = c.windll.user32
    stamp = last_input()
    check(((c.windll.kernel32.GetTickCount() - stamp) & 0xffffffff) >= 60000,
          "Desktop occupied, no window opened")
    title = "RustDesk UIA " + uuid.uuid4().hex
    script = FIXTURE.replace("RustDesk UIA regression fixture", title).replace(
        "$form.TopMost = $true", "$form.ShowInTaskbar = $false").replace(
        "$label.Text = 'Clicked'", "$label.Text = 'Saved ' + $edit.Text").replace(
        "$form.Add_Shown", """
$password = New-Object System.Windows.Forms.TextBox
$password.Name = 'uia_password'
$password.UseSystemPasswordChar = $true
$password.AccessibleName = 'SecretFixture'
$password.Text = 'SecretFixture'
$password.SetBounds(20,220,300,30)
$form.Controls.Add($password)
$form.Add_Shown""").replace("WriteLine('READY')", "WriteLine($form.Handle.ToInt64())")
    ps = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    fixture = sp.Popen([ps, "-NoProfile", "-NonInteractive", "-Sta", "-Command", script],
                       stdout=sp.PIPE, creationflags=sp.CREATE_NO_WINDOW)
    try:
        ready = queue.Queue()
        threading.Thread(target=lambda: ready.put(fixture.stdout.readline()), daemon=True).start()
        hwnd = int(ready.get(timeout=30))

        def guard():
            pid = c.c_uint()
            user.GetWindowThreadProcessId(hwnd, c.byref(pid))
            check(pid.value == fixture.pid and fixture.poll() is None, "Fixture closed")
            check(last_input() == stamp, "Input changed, stopped")
            check(user.GetForegroundWindow() == hwnd, "Fixture lost foreground")

        for provider in ("native", "powershell"):
            print(json.dumps({provider: measure(exe, provider, guard, hwnd)}), flush=True)
    finally:
        if fixture.poll() is None:
            fixture.terminate()
        fixture.wait(timeout=10)


if __name__ == "__main__":
    benchmark(sys.argv[1])
