"""Opt-in checks against a built MCP executable; never opens a remote connection."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest

EXECUTABLE = os.environ.get("RUSTDESK_MCP_TEST_EXECUTABLE")


@unittest.skipUnless(EXECUTABLE, "set RUSTDESK_MCP_TEST_EXECUTABLE to a built MCP executable")
class ProcessWorkerTest(unittest.TestCase):
    @unittest.skipUnless(sys.platform == "win32" and os.environ.get('RUSTDESK_MCP_TEST_RECONCILE_CLI') == '1', "Windows process-check recovery CLI")
    def test_windows_reconcile_worker_crash_checks_real_process_tree(self):
        with tempfile.TemporaryDirectory(prefix="mcp-reconcile-") as directory:
            root = Path(directory)
            job = root / "crashed"
            job.mkdir(mode=0o700)
            script = "import pathlib,time; pathlib.Path('started').write_text('ready'); time.sleep(60); pathlib.Path('leaked').write_text('bad')"
            request = {"job_id": "crashed", "executable": sys.executable,
                       "args": ["-c", script], "cwd": str(root), "timeout_ms": 90000}
            (job / 'request.json').write_text(json.dumps(request), encoding='utf-8')
            (job / 'state.json').write_text(json.dumps({"job_id":"crashed", "state":"starting", "updated_at_ms":int(time.time()*1000), "exit_code":None}), encoding='utf-8')
            worker = subprocess.Popen([EXECUTABLE, '--mcp-process-worker', str(job)])
            try:
                deadline = time.monotonic() + 15
                state = None
                while time.monotonic() < deadline:
                    try:
                        state = json.loads((job / 'state.json').read_text(encoding='utf-8'))
                    except (PermissionError, json.JSONDecodeError):
                        pass
                    if state and state.get('state') == 'running' and (root / 'started').exists():
                        break
                    time.sleep(.05)
                else:
                    self.fail('Worker did not persist running identity/containment evidence')
                live = subprocess.run([EXECUTABLE, '--mcp-reconcile-job', str(job)], capture_output=True, text=True, check=True)
                self.assertFalse(json.loads(live.stdout)['reconciled'])
                worker.kill()
                worker.wait(timeout=5)
                state['updated_at_ms'] = 1
                (job / 'state.json').write_text(json.dumps(state), encoding='utf-8')
                deadline = time.monotonic() + 5
                while time.monotonic() < deadline:
                    probe = subprocess.run([EXECUTABLE, '--mcp-reconcile-job', str(job)], capture_output=True, text=True, check=True)
                    recovered = json.loads(probe.stdout)
                    if recovered['reconciled']:
                        break
                    time.sleep(.1)
                else:
                    self.fail('Killed worker/process tree was not reconciled: ' + probe.stdout)
                self.assertEqual(recovered['job']['state'], 'failed')
                self.assertEqual(recovered['job']['execution_outcome'], 'unknown')
                self.assertIsNone(recovered['job']['exit_code'])
                self.assertIsNone(recovered['job']['success'])
                self.assertTrue(recovered['active_slot_released'])
                self.assertEqual(json.loads((job / 'state.json').read_text())['updated_at_ms'], 1)
                self.assertFalse((root / 'leaked').exists())
            finally:
                if worker.poll() is None:
                    worker.kill()
                    worker.wait(timeout=5)

    def run_worker(self, code, *, timeout=30000, arguments=(), cancel=False, descendant=False, request_overrides=None, close_transport=False, block_state=False):
        with tempfile.TemporaryDirectory(prefix="mcp-worker-") as directory:
            root = Path(directory)
            # Production Store paths are <store>/<job_id>; recovery binds both.
            job = root / "entry-test"
            job.mkdir(mode=0o700)
            request = {"job_id": "entry-test", "executable": sys.executable,
                       "args": ["-c", code, *arguments], "cwd": str(root), "timeout_ms": timeout}
            if request_overrides:
                request.update(request_overrides)
            (job / "request.json").write_text(json.dumps(request), encoding="utf-8")
            (job / "state.json").write_text(json.dumps({
                "job_id": "entry-test", "state": "starting", "exit_code": None,
                "updated_at_ms": int(time.time() * 1000)}), encoding="utf-8")
            stdio = subprocess.PIPE if close_transport else subprocess.DEVNULL
            worker_errors = (root / "worker-entry.stderr").open("wb")
            process = subprocess.Popen([EXECUTABLE, "--mcp-process-worker", str(job)],
                                       stdin=stdio, stdout=stdio,
                                       stderr=stdio if close_transport else worker_errors)
            state_reader = None
            try:
                deadline = time.monotonic() + 30
                cancellation_sent = False
                transport_closed = False
                while time.monotonic() < deadline:
                    if process.poll() is not None:
                        break
                    if cancel and (root / "started").is_file() and not cancellation_sent:
                        (job / "cancel.json").write_text("{}", encoding="utf-8")
                        cancellation_sent = True
                    if block_state and (root / "started").is_file() and state_reader is None:
                        try:
                            state_reader = (job / "state.json").open("rb")
                        except PermissionError:
                            pass  # Retry if the worker is replacing the record at this instant.
                        else:
                            (root / "state_locked").write_text("ready", encoding="utf-8")
                    if close_transport and (root / "started").is_file() and not transport_closed:
                        for stream in (process.stdin, process.stdout, process.stderr):
                            stream.close()
                        transport_closed = True
                        (root / "transport_closed").write_text("ready", encoding="utf-8")
                    time.sleep(0.02)
                else:
                    self.fail("Built executable did not complete its worker entry point")
                process.wait(timeout=5)
                worker_errors.close()
                diagnostic = (root / "worker-entry.stderr").read_bytes()[-8192:].decode("utf-8", errors="replace")
                self.assertEqual(process.returncode, 0, "Worker exited unsuccessfully: " + diagnostic)
                if close_transport:
                    self.assertTrue(transport_closed, "Worker did not reach the disconnection barrier")
                # Python's Windows file handles conflict with the worker's state replacement.
                final_path = job / "result.json"
                state = json.loads((final_path if final_path.exists() else job / "state.json").read_text(encoding="utf-8"))
                result = {"state": state, "stdout": (job / "stdout.log").read_bytes(),
                          "stderr": (job / "stderr.log").read_bytes()}
                result['tail_snapshots'] = {stream:(job / (stream + '.tail')).read_bytes()
                                            for stream in ('stdout','stderr') if (job / (stream + '.tail')).exists()}
                if descendant:
                    self.assertTrue((root / "started").exists(), "Grandchild did not start; cleanup was not exercised")
                    time.sleep(2)
                    self.assertFalse((root / "leaked").exists(), "Grandchild survived task cleanup")
                return result
            finally:
                worker_errors.close()
                if state_reader is not None:
                    state_reader.close()
                if close_transport:
                    for stream in (process.stdin, process.stdout, process.stderr):
                        stream.close()
                if process.poll() is None:
                    process.kill()
                    process.wait(timeout=5)

    def test_streams_exit_code_and_literal_arguments(self):
        result = self.run_worker(
            "import sys; sys.stdout.buffer.write(sys.argv[1].encode('utf-8')); "
            "sys.stderr.write('error-stream'); sys.exit(7)", arguments=("中文 $(literal)",))
        self.assertEqual(result["state"]["state"], "exited")
        self.assertEqual(result["state"]["exit_code"], 7)
        self.assertFalse(result["state"]["success"])
        self.assertEqual(result["stdout"].decode("utf-8"), "中文 $(literal)")
        self.assertEqual(result["stderr"], b"error-stream")

    def test_worker_and_child_outlive_closed_launcher_stdio(self):
        child = ("import pathlib,time; pathlib.Path('started').write_text('ready'); "
                 "\nwhile not pathlib.Path('transport_closed').exists(): time.sleep(0.02)\n"
                 "time.sleep(0.5); print('child-after-disconnect')")
        result = self.run_worker(
            "import subprocess,sys; sys.exit(subprocess.call([sys.executable,'-c',%r]))" % child,
            close_transport=True)
        self.assertTrue(result["state"]["success"], result)
        self.assertEqual(result["stdout"].strip(), b"child-after-disconnect")
        self.assertEqual(result["state"]["termination_reason"], "process_exit")
        self.assertFalse(result["state"]["termination_requested"])

    def test_empty_environment_and_removal_reach_the_real_worker(self):
        result = self.run_worker(
            "import os; print(repr(os.environ.get('MCP_EMPTY_VALUE'))); print('PATH' in os.environ)",
            request_overrides={"env": [{"name": "MCP_EMPTY_VALUE", "value": ""}], "unset_env": ["PATH"]})
        self.assertTrue(result["state"]["success"], result)
        self.assertEqual(result["stdout"].splitlines(), [b"''", b"False"])

    def test_discarded_logs_never_reach_disk(self):
        result = self.run_worker("import sys; print('private-out'); sys.stderr.write('private-err')",
                                 request_overrides={"retain_logs": False})
        self.assertTrue(result["state"]["success"], result)
        self.assertFalse(result["state"]["logs_retained"])
        self.assertEqual(result["stdout"], b"")
        self.assertEqual(result["stderr"], b"")

    def test_head_tail_keeps_the_last_compiler_error_after_the_limit(self):
        import hashlib
        result = self.run_worker("import sys; sys.stdout.buffer.write(b'begin\\n' + b'x'*8192 + b'\\nfinal-error\\n'); sys.exit(7)",
                                 request_overrides={'max_log_bytes':1024,'log_limit_policy':'head_tail'})
        self.assertEqual(result['state']['exit_code'],7)
        self.assertTrue(result['stdout'].startswith(b'begin\n'))
        header,tail = result['tail_snapshots']['stdout'].split(b'\n',1)
        metadata = json.loads(header)
        self.assertTrue(tail.endswith(b'final-error\n'))
        self.assertEqual(metadata['sha256'],hashlib.sha256(tail).hexdigest())
        self.assertGreater(metadata['tail_offset'],metadata['prefix_bytes'])
        self.assertLessEqual(len(result['stdout'])+len(tail),1024)

    @unittest.skipUnless(sys.platform == "win32", "Windows file sharing")
    def test_heartbeat_sharing_failure_does_not_kill_the_command(self):
        result = self.run_worker(
            "import pathlib,time; deadline=time.monotonic()+5\n"
            "while True:\n"
            "    try:\n"
            "        f=pathlib.Path('entry-test/state.json').open('rb')\n"
            "        break\n"
            "    except PermissionError:\n"
            "        if time.monotonic() >= deadline: raise\n"
            "        time.sleep(0.02)\n"
            "time.sleep(3); f.close(); print('survived-state-reader')")
        self.assertTrue(result["state"]["success"], result)
        self.assertFalse(result["state"]["termination_requested"])
        self.assertEqual(result["state"]["monitor_warning"]["operation"], "MoveFileExW")
        self.assertTrue(result["state"]["monitor_warning"]["target"].endswith("state.json"))
        self.assertIn(b"survived-state-reader", result["stdout"])

    @unittest.skipUnless(sys.platform == "win32", "Windows final record sharing")
    def test_exit_is_saved_while_an_external_reader_blocks_state_replacement(self):
        result = self.run_worker(
            "import pathlib,time,sys; pathlib.Path('started').write_text('ready'); "
            "\nwhile not pathlib.Path('state_locked').exists(): time.sleep(0.02)\n"
            "time.sleep(2); print('all-checks-complete'); sys.exit(7)", block_state=True)
        self.assertEqual(result["state"]["state"], "exited", result)
        self.assertEqual(result["state"]["exit_code"], 7)
        self.assertFalse(result["state"]["termination_requested"])
        self.assertEqual(result["state"]["monitor_warning"]["stage"], "completion_write")
        self.assertEqual(result["state"]["monitor_warning"]["operation"], "MoveFileExW")
        self.assertIn(b"all-checks-complete", result["stdout"])

    @unittest.skipUnless(sys.platform == "win32", "Windows explicit shell grammar")
    def test_windows_shells_preserve_quoted_paths_and_scripts(self):
        with tempfile.TemporaryDirectory(prefix="mcp shell space ") as directory:
            script = Path(directory) / "build environment.cmd"
            script.write_text("@echo off\necho quoted-path-ok\nexit /b 0\n", encoding="ascii")
            for command in ['call "%s"' % script, 'echo >nul && call "%s"' % script]:
                result = self.run_worker("", request_overrides={
                    "executable": os.environ.get("COMSPEC", "cmd.exe"), "shell": "cmd",
                    "args": [command]})
                self.assertTrue(result["state"]["success"], result)
                self.assertIn(b"quoted-path-ok", result["stdout"])
        result = self.run_worker("", request_overrides={
            "executable": "powershell.exe", "shell": "powershell",
            "args": ["Write-Output 'space and \"literal quote\"'; exit 7"]})
        self.assertEqual(result["state"]["exit_code"], 7, result)
        self.assertIn(b'space and "literal quote"', result["stdout"])
        result = self.run_worker("", request_overrides={
            "executable": "powershell.exe", "shell": "powershell",
            "args": ["using namespace System\nparam()\nWrite-Output $ProgressPreference; Write-Progress -Activity 'test'; exit 0"]})
        self.assertTrue(result["state"]["success"], result)
        self.assertIn(b'SilentlyContinue', result["stdout"])
        self.assertNotIn(b'<PR ', result["stderr"])

    @unittest.skipUnless(sys.platform == "win32", "Windows PowerShell exit status")
    def test_powershell_propagates_errors_and_native_status(self):
        for script, code in [
            ("Get-RustDeskMissingCommand; Write-Output 'unreachable'", 1),
            ("Write-Error 'failed'; Write-Output 'unreachable'", 1),
            ("throw 'failed'", 1),
            ("cmd /d /c exit 42", 42),
            ("cmd /d /c exit 42; exit 0", 0),
            ("try { throw 'handled' } catch { Write-Output 'ok' }", 0),
            ("[Console]::Error.WriteLine('warning')", 0),
        ]:
            with self.subTest(script=script):
                result = self.run_worker("", timeout=20000, request_overrides={
                    "executable": "powershell.exe", "shell": "powershell", "args": [script]})
                self.assertEqual(result["state"]["exit_code"], code, result)
                self.assertEqual(result["state"]["success"], code == 0, result)
                self.assertNotIn(b"unreachable", result["stdout"])

    def test_cancel_running_command(self):
        result = self.run_worker(
            "import time,pathlib; pathlib.Path('started').write_text('ready'); time.sleep(60)",
            cancel=True)
        self.assertEqual(result["state"]["state"], "cancelled")
        self.assertTrue(result["state"]["termination_requested"])
        self.assertEqual(result["state"]["termination_reason"], "cancelled")
        self.assertIsNotNone(result["state"]["exit_code"] if sys.platform == "win32" else result["state"]["signal"])

    def test_spawn_failure_preserves_os_error_and_stage(self):
        result = self.run_worker("", request_overrides={
            "executable": str(Path(tempfile.gettempdir()) / "missing-mcp-command-no-such-executable")})
        self.assertEqual(result["state"]["state"], "failed")
        self.assertEqual(result["state"]["failure_stage"], "command_start")
        self.assertIsNotNone(result["state"]["failure"]["os_error"])
        self.assertIsNone(result["state"]["exit_code"])
        self.assertFalse(result["state"]["termination_requested"])

    @unittest.skipUnless(sys.platform == "win32", "Windows process creation diagnostics")
    def test_windows_invalid_executable_is_not_a_compiler_exit(self):
        with tempfile.TemporaryDirectory(prefix="mcp-invalid-exe-") as directory:
            executable = Path(directory) / "invalid.exe"
            executable.write_bytes(b"This is not a PE executable")
            # Probe this Windows loader instead of assuming every runner returns 193.
            with self.assertRaises(OSError) as native_error:
                subprocess.run([str(executable), "-c", ""], executable=str(executable), stdin=subprocess.DEVNULL,
                               stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=5,
                               creationflags=0x08000004)  # CREATE_NO_WINDOW | CREATE_SUSPENDED
            expected_error = native_error.exception.winerror
            self.assertIn(expected_error, (193, 216))  # Bad format or machine type mismatch.
            result = self.run_worker("", request_overrides={"executable": str(executable)})
        self.assertEqual(result["state"]["state"], "failed")
        self.assertEqual(result["state"]["failure_stage"], "command_start")
        self.assertEqual(result["state"]["failure"]["operation"], "CreateProcessW")
        self.assertEqual(result["state"]["failure"]["win32_error"], expected_error)
        self.assertEqual(result["state"]["failure"]["os_error"], expected_error)
        self.assertIsNone(result["state"]["exit_code"])
        self.assertFalse(result["state"]["termination_requested"])

    @unittest.skipUnless(sys.platform == "win32", "Windows unsigned exit status")
    def test_windows_access_denied_exit_code_is_preserved(self):
        result = self.run_worker("import ctypes; ctypes.windll.kernel32.ExitProcess(0x80070005)")
        self.assertEqual(result["state"]["state"], "exited")
        self.assertEqual(result["state"]["exit_code_hex"], "0x80070005")
        self.assertEqual(result["state"]["termination_reason"], "process_exit")
        self.assertFalse(result["state"]["termination_requested"])
        self.assertNotIn("failure_stage", result["state"])

    def test_log_truncation_preserves_exit_code_and_drains_both_pipes(self):
        for code in (0, 7):
            result = self.run_worker(
                "import sys; sys.stdout.buffer.write(b'x' * 1048576); "
                "sys.stderr.buffer.write(b'y' * 1048576); sys.exit(%d)" % code,
                request_overrides={"max_log_bytes": 1024})
            self.assertEqual(result["state"]["state"], "exited", result)
            self.assertEqual(result["state"]["exit_code"], code)
            self.assertEqual(result["state"]["success"], code == 0)
            self.assertTrue(result["state"]["logs_truncated"])
            self.assertEqual(result["stdout"], b'x' * 1024)
            self.assertEqual(result["stderr"], b'y' * 1024)

    def test_explicit_log_limit_terminates_tree(self):
        child = ("import time,pathlib; pathlib.Path('started').write_text('ready'); "
                 "time.sleep(2); pathlib.Path('leaked').write_text('bad')")
        result = self.run_worker(
            "import subprocess,sys,time,pathlib; subprocess.Popen([sys.executable,'-c',%r]); "
            "\nwhile not pathlib.Path('started').exists(): time.sleep(0.02)\n"
            "while True: sys.stdout.buffer.write(b'x' * 65536); sys.stdout.flush()" % child,
            descendant=True, request_overrides={"max_log_bytes": 1024, "log_limit_policy": "terminate"})
        self.assertEqual(result["state"]["state"], "log_limit", result)
        self.assertTrue(result["state"]["logs_truncated"])
        self.assertFalse(result["state"]["success"])

    def test_truncated_output_does_not_disable_timeout(self):
        result = self.run_worker(
            "import sys,time; sys.stdout.buffer.write(b'x' * 65536); sys.stdout.flush(); time.sleep(60)",
            timeout=1000, request_overrides={"max_log_bytes": 1024})
        self.assertEqual(result["state"]["state"], "timed_out", result)
        self.assertTrue(result["state"]["logs_truncated"])
        self.assertEqual(result["state"]["termination_reason"], "timed_out")
        self.assertTrue(result["state"]["termination_requested"])

    def test_failed_parent_also_cleans_up_grandchild(self):
        child = ("import time,pathlib; pathlib.Path('started').write_text('ready'); "
                 "time.sleep(2); pathlib.Path('leaked').write_text('bad')")
        result = self.run_worker(
            "import subprocess,sys,time,pathlib; subprocess.Popen([sys.executable,'-c',%r]); "
            "\nwhile not pathlib.Path('started').exists(): time.sleep(0.02)\n"
            "sys.exit(7)" % child, descendant=True)
        self.assertEqual(result["state"]["state"], "exited", result)
        self.assertEqual(result["state"]["exit_code"], 7)

    @unittest.skipUnless(sys.platform == "win32", "Windows environment script")
    def test_environment_script_and_direct_argv(self):
        with tempfile.TemporaryDirectory(prefix="mcp setup space ") as directory:
            script = Path(directory) / "setup environment.cmd"
            script.write_text('@echo off\nset "MCP_SETUP_VALUE=from-script"\nset "MCP_SETUP_REMOVE=present"\n'
                              'set "MCP_SETUP_ARGUMENT=%~1"\necho setup-output\nexit /b 0\n', encoding="ascii")
            literal = 'spaces & percent% quote" caret^ 中文'
            result = self.run_worker(
                "import os,sys,json; print(json.dumps([os.environ.get('MCP_SETUP_VALUE'), "
                "os.environ.get('MCP_SETUP_REMOVE'),os.environ.get('MCP_SETUP_ARGUMENT'),sys.argv[1]]))",
                arguments=[literal], request_overrides={
                    "environment_script": {"path": str(script), "args": ["x64 argument"]},
                    "env": [{"name": "MCP_SETUP_VALUE", "value": "override"}],
                    "unset_env": ["MCP_SETUP_REMOVE"]})
            self.assertTrue(result["state"]["success"], result)
            self.assertEqual(result["state"]["setup_exit_code"], 0)
            self.assertEqual(json.loads(result["stdout"]), ["override", None, "x64 argument", literal])

    @unittest.skipUnless(sys.platform == "win32", "Windows setup failure/timeout")
    def test_environment_failure_and_timeout_never_launch_command(self):
        with tempfile.TemporaryDirectory(prefix="mcp setup ") as directory:
            script = Path(directory) / "fail.cmd"
            for body, options, expected in [
                ("@exit /b 7\n", {}, "failed"),
                ("@ping -n 10 127.0.0.1 >nul\n", {"timeout_ms": 100}, "timed_out"),
            ]:
                script.write_text(body, encoding="ascii")
                result = self.run_worker("print('must-not-start')", request_overrides={
                    "environment_script": {"path": str(script), **options}})
                self.assertEqual(result["state"]["state"], expected, result)
                self.assertEqual(result["stdout"], b"")
                self.assertNotIn("pid", result["state"])
            script.write_text("@echo ready>started\n@ping -n 10 127.0.0.1 >nul\n", encoding="ascii")
            result = self.run_worker("print('must-not-start')", cancel=True, request_overrides={
                "environment_script": {"path": str(script)}})
            self.assertEqual(result["state"]["state"], "cancelled", result)
            self.assertEqual(result["stdout"], b"")

    def test_timeout_cleans_up_grandchild(self):
        child = ("import time,pathlib; pathlib.Path('started').write_text('ready'); "
                 "time.sleep(2); pathlib.Path('leaked').write_text('bad')")
        result = self.run_worker(
            "import subprocess,sys,time; subprocess.Popen([sys.executable,'-c',%r]); time.sleep(60)" % child,
            timeout=1500, descendant=True)
        self.assertEqual(result["state"]["state"], "timed_out")

    def test_cancel_cleans_up_grandchild(self):
        child = ("import time,pathlib; pathlib.Path('started').write_text('ready'); "
                 "time.sleep(2); pathlib.Path('leaked').write_text('bad')")
        result = self.run_worker(
            "import subprocess,sys,time; subprocess.Popen([sys.executable,'-c',%r]); time.sleep(60)" % child,
            cancel=True, descendant=True)
        self.assertEqual(result["state"]["state"], "cancelled")

    @unittest.skipUnless(sys.platform == "win32", "Windows Job Object cleanup")
    def test_worker_termination_cleans_up_process_tree(self):
        with tempfile.TemporaryDirectory(prefix="mcp-worker-exit-") as directory:
            root = Path(directory)
            job = root / "exit-test"
            job.mkdir(mode=0o700)
            child = ("import time,pathlib; pathlib.Path('started').write_text('ready'); "
                     "time.sleep(2); pathlib.Path('leaked').write_text('bad')")
            code = "import subprocess,sys,time; subprocess.Popen([sys.executable,'-c',%r]); time.sleep(60)" % child
            (job / "request.json").write_text(json.dumps({
                "job_id": "exit-test", "executable": sys.executable,
                "args": ["-c", code], "cwd": str(root), "timeout_ms": 30000,
            }), encoding="utf-8")
            (job / "state.json").write_text(json.dumps({
                "job_id": "exit-test", "state": "starting", "exit_code": None,
                "updated_at_ms": int(time.time() * 1000),
            }), encoding="utf-8")
            process = subprocess.Popen([EXECUTABLE, "--mcp-process-worker", str(job)],
                                       stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                       stderr=subprocess.DEVNULL)
            try:
                deadline = time.monotonic() + 10
                while not (root / "started").is_file():
                    self.assertIsNone(process.poll(), "Worker exited before its grandchild started")
                    self.assertLess(time.monotonic(), deadline, "Grandchild did not start")
                    time.sleep(0.02)
                process.kill()
                process.wait(timeout=5)
                time.sleep(2.5)
                self.assertFalse((root / "leaked").exists(), "Worker exit left its process tree alive")
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait(timeout=5)


if __name__ == "__main__":
    unittest.main()
