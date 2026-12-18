"""Drive the Alpine serial console. VM restarts share only the test disks and NVRAM."""
from contextlib import contextmanager
import os
import select
import subprocess
import sys
import time


@contextmanager
def vm():
    with subprocess.Popen(sys.argv[1:], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        pending = b""

        def expect(token):
            nonlocal pending
            deadline = time.monotonic() + 45
            while token not in pending:
                wait = max(deadline - time.monotonic(), 0)
                if not select.select([proc.stdout], [], [], wait)[0]:
                    raise TimeoutError(token)
                chunk = os.read(proc.stdout.fileno(), 4096)
                if not chunk:
                    raise RuntimeError(f"VM stopped before {token!r}")
                sys.stdout.buffer.write(chunk)
                sys.stdout.flush()
                pending += chunk
            before, pending = pending.split(token, 1)
            assert b"yukiboot:" not in before, before
            return before

        def send(key):
            proc.stdin.write(key)
            proc.stdin.flush()

        try:
            yield expect, send
        finally:
            if proc.poll() is None:
                proc.terminate()


# Ratatui can emit cursor movements instead of spaces between words.
prompt = b"3s"
default_prompt = b"10s"
with vm() as (expect, send):
    expect(b"No console check passed")
    expect(b"testdisk=A")
    expect(prompt)
    send(b"?")
    time.sleep(4)
    send(b"j\x1b[B\r")
    reboot_output = expect(b"testdisk=B")
    assert b"\x1b[?1049l" not in reboot_output
    expect(default_prompt)
    start = time.monotonic()
    expect(b"Continued (0)")
    assert 9 <= time.monotonic() - start < 15

with vm() as (expect, send):
    expect(b"testdisk=A")
    expect(prompt)
    expect(b"testdisk=B")
    expect(default_prompt)
    send(b"\r")
    expect(b"Continued (0)")

with vm() as (expect, send):
    expect(b"testdisk=A")
    expect(prompt)
    send(b"0")
    continue_output = expect(b"Continued (0)")
    assert b"\x1b[?1049l" in continue_output
    expect(b"Interface")
    send(b"\x1b[C")
    expect(b"Manual choice (0)")
    expect(b"VT redraw passed")

with vm() as (expect, send):
    expect(b"testdisk=A")
    expect(prompt)
    send(b"f")
    expect(b"EFI Firmware Setup")

print("\nQEMU tests passed")
