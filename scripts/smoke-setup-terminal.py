"""Exercise the real offline OpenRouter key prompt in PTY and ConPTY sessions."""

import errno
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

if os.name == "nt":
    from winpty import PtyProcess
else:
    import fcntl
    import pty
    import select
    import struct
    import termios

KEY = b"sk-or-v1-dummy-terminal-key-0123456789"
PROMPT = b"OpenRouter API key (hidden)"
TIMEOUT = 12


class UnixTerminal:
    def __init__(self, argv, root, env):
        self.master, self.slave = pty.openpty()
        try:
            fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack("HHHH", 35, 140, 0, 0))
            self.original = termios.tcgetattr(self.slave)
            # Exercise restoration even for ECHONL, which is normally disabled.
            self.guard_flags = termios.ECHO | termios.ECHONL | termios.ISIG
            self.original[3] |= self.guard_flags
            termios.tcsetattr(self.slave, termios.TCSANOW, self.original)
            self.child = subprocess.Popen(
                argv, cwd=root, env=env,
                stdin=self.slave, stdout=self.slave, stderr=self.slave,
            )
        except BaseException:
            os.close(self.master)
            os.close(self.slave)
            raise

    def read(self):
        if select.select([self.master], [], [], 0.1)[0]:
            try:
                return os.read(self.master, 8192)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
        return b""

    def send(self, keys):
        assert os.write(self.master, keys) == len(keys), "incomplete PTY write"

    def paste_key(self):
        self.wait_for_canonical_mode(False)
        # After each key, console restores its previous mode before cliclack
        # redraws. Block that redraw to exercise the between-keystrokes window.
        termios.tcflow(self.slave, termios.TCOOFF)
        try:
            self.send(KEY[:1])
            self.wait_for_canonical_mode(True)
            flags = termios.tcgetattr(self.slave)[3]
            assert not flags & self.guard_flags, "terminal guard was disabled between keystrokes"
            self.send(KEY[1:])
        finally:
            termios.tcflow(self.slave, termios.TCOON)

    def wait_for_canonical_mode(self, expected):
        deadline = time.monotonic() + TIMEOUT
        while time.monotonic() < deadline:
            flags = termios.tcgetattr(self.slave)[3]
            if bool(flags & termios.ICANON) == expected:
                return
            time.sleep(0.01)
        raise AssertionError("PTY did not enter the expected input mode")

    def status(self):
        return self.child.poll()

    def check_restored(self):
        assert termios.tcgetattr(self.slave) == self.original, "terminal mode changed"

    def close(self):
        try:
            if self.child.poll() is None:
                self.child.kill()
                self.child.wait(timeout=2)
        finally:
            os.close(self.master)
            os.close(self.slave)


class WindowsTerminal:
    def __init__(self, argv, root, env):
        self.child = PtyProcess.spawn(argv, cwd=str(root), env=env, dimensions=(35, 140))
        self.child.fileobj.settimeout(0.1)

    def read(self):
        try:
            return self.child.fileobj.recv(8192)
        except TimeoutError:
            return b""

    def send(self, keys):
        self.child.write(keys.decode("ascii"))

    def paste_key(self):
        self.send(KEY)

    def status(self):
        if self.child.isalive():
            return None
        return self.child.exitstatus

    def check_restored(self):
        # The Unix guard has no counterpart in the Windows console path.
        pass

    def close(self):
        try:
            self.child.close(force=True)
        finally:
            self.child.fileobj.close()


def read_until(terminal, transcript, condition, reason):
    deadline = time.monotonic() + TIMEOUT
    while not condition() and time.monotonic() < deadline:
        transcript.extend(terminal.read())
    assert condition(), reason


def drain_output(terminal, transcript):
    deadline = time.monotonic() + 2
    idle_until = time.monotonic() + 0.5
    while time.monotonic() < min(deadline, idle_until):
        chunk = terminal.read()
        if chunk:
            transcript.extend(chunk)
            idle_until = time.monotonic() + 0.5
        else:
            time.sleep(0.01)
    assert time.monotonic() >= idle_until, "terminal output did not drain"


def create_release_fixture(root):
    suffix = ".exe" if os.name == "nt" else ""
    for name in ("aivtuber-app", "speech-vad-sidecar", "speech-stt-worker", "local-tts-sidecar"):
        (root / (name + suffix)).write_bytes(b"offline test fixture")
    page = root / "renderer/local-avatar/dist/index.html"
    page.parent.mkdir(parents=True)
    page.write_text("<html></html>", encoding="utf-8")
    descriptors = "examples/starter-reaction-pack/descriptors"
    repo = Path(__file__).resolve().parents[1]
    shutil.copytree(repo / descriptors, root / descriptors)


def exercise(binary, keys, expected_status):
    env = {key: value for key, value in os.environ.items() if key.upper() != "OPENROUTER_API_KEY"}
    env["TERM"] = "xterm"
    with tempfile.TemporaryDirectory(prefix="aivtuber-setup-terminal-") as folder:
        root = Path(folder)
        if expected_status == 0:
            create_release_fixture(root)
        argv = [
            str(binary), "hybrid", "--root", str(root), "--offline", "--skip",
            "llama,llm,vad,stt,tts,avatar,audio",
        ]
        terminal_type = WindowsTerminal if os.name == "nt" else UnixTerminal
        terminal = terminal_type(argv, root, env)
        transcript = bytearray()
        try:
            read_until(terminal, transcript, lambda: PROMPT in transcript, "key prompt did not open")
            # Burst the sentinel into the prompt. Leave it active
            # before submitting/cancelling so ConPTY can deliver its redraws.
            terminal.paste_key()
            for _ in range(4):
                transcript.extend(terminal.read())
            terminal.send(keys)
            read_until(terminal, transcript, lambda: terminal.status() is not None, "setup did not exit")
            assert terminal.status() == expected_status, f"unexpected exit: {terminal.status()}"
            terminal.check_restored()
            if expected_status == 0:
                profile = (root / "hybrid-profile.env").read_bytes().splitlines()
                assert b"AIVTUBER_OPENAI_API_KEY=" + KEY in profile, "pasted key was not saved"
            else:
                assert not list(root.iterdir()), "cancelled setup changed the temporary root"
        finally:
            try:
                drain_output(terminal, transcript)
                assert KEY not in transcript, "raw dummy key was present in the terminal transcript"
            finally:
                terminal.close()


if __name__ == "__main__":
    cli = Path(sys.argv[1]).resolve(strict=True)
    exercise(cli, b"\r", 0)
    exercise(cli, b"\x1b", 130)
    exercise(cli, b"\x03", 130)
    print("Setup terminal smoke passed: masked paste, Esc/Ctrl+C, and Unix mode restoration")
