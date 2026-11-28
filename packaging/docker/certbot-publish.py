"""Publish a complete, matching PEM chain and key to OmniMem's volume."""

import os
from pathlib import Path
import ssl
import sys
import tempfile


def check_pair(path):
    ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER).load_cert_chain(path, password=b"")


def publish(source, target, owner):
    pem = (source / "fullchain.pem").read_bytes() + b"\n" + (source / "privkey.pem").read_bytes()
    if target.exists() and target.read_bytes() == pem:
        return

    # mkstemp creates a private file. Verify the pair and sync the file
    # before replacing the only name the server reads.
    fd, name = tempfile.mkstemp(dir=target.parent, suffix=".new")
    try:
        with os.fdopen(fd, "wb") as out:
            out.write(pem)
            out.flush()
            check_pair(name)
            os.fchown(out.fileno(), *owner)
            os.fsync(out.fileno())
        os.replace(name, target)
        directory = os.open(target.parent, os.O_RDONLY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
    finally:
        Path(name).unlink(missing_ok=True)


def publish_available(live, shared, owner):
    target = shared / "identity.pem"
    try:
        publish(live, target, owner)
    except (FileNotFoundError, ssl.SSLError):
        # The previous Compose example copied two files here. If the live
        # lineage is missing or incomplete, a valid old pair can still start
        # the server offline. Never roll back a published identity.
        if not target.exists() and (shared / "fullchain.pem").is_file():
            publish(shared, target, owner)
        elif (live / "fullchain.pem").exists():
            raise


if __name__ == "__main__":
    if sys.argv[1:] == ["--check"]:
        check_pair("/tls/identity.pem")
    else:
        publish_available(
            Path("/etc/letsencrypt/live") / os.environ["DOMAIN"], Path("/tls"), (1000, 1000)
        )
