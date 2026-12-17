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


prompt = b"Type a number or continue in 3 seconds: "
default_prompt = b"Type a number or continue in 10 seconds: "
with vm() as (expect, send):
    expect(b"No console check passed")
    expect(b"testdisk=A")
    expect(prompt)
    send(b"9")
    assert b"9" not in expect(b"Type a number: ")
    time.sleep(4)
    send(b"2")
    expect(b"testdisk=B")
    expect(default_prompt)
    for seconds in range(9, 1, -1):
        expect(f"\rType a number or continue in {seconds} seconds: ".encode())
    expect(b"\rType a number or continue in 1 second: ")
    expect(b"Continued (0)")

with vm() as (expect, send):
    expect(b"testdisk=A")
    expect(b"or boot 2 in 3 seconds: ")
    expect(b"testdisk=B")
    expect(default_prompt)
    send(b"\r")
    expect(b"Continued (0)")

with vm() as (expect, send):
    expect(b"testdisk=A")
    expect(prompt)
    send(b"0")
    expect(b"Continued (0)")
    expect(b"Type a number: ")
    send(b"\r")
    expect(b"Manual choice (0)")

with vm() as (expect, send):
    expect(b"testdisk=A")
    expect(prompt)
    send(b"f")
    expect(b"EFI Firmware Setup")

print("\nQEMU tests passed")
