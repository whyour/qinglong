import sys
import time

identity, steps = sys.argv[1:]
print(f"START {identity} {time.time_ns() // 1000}", flush=True)
from hashlib import sha256

digest = identity.encode()
for _ in range(int(steps)):
    digest = sha256(digest).hexdigest().encode()
for line in range(32):
    print(f"LINE {identity} {line} {digest.decode()}")
print(f"DONE {identity}")
