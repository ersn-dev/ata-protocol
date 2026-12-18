"""Allowlist CONNECT proxy: the only way out of the pilot's internal docker network.

PILOT_ALLOW_HOSTS is a comma-separated list of host names (exact match, port 443 only).
Every decision is logged to stdout as one JSON object per line.
"""
import asyncio
import json
import os
import sys
import time

ALLOW = {h.strip().lower() for h in os.environ.get("PILOT_ALLOW_HOSTS", "api.anthropic.com").split(",") if h.strip()}


def log(**kw):
    kw["t"] = round(time.time(), 3)
    print(json.dumps(kw), flush=True)


async def pipe(r, w):
    try:
        while data := await r.read(65536):
            w.write(data)
            await w.drain()
    except Exception:
        pass
    finally:
        try:
            w.close()
        except Exception:
            pass


async def handle(cr, cw):
    try:
        line = await asyncio.wait_for(cr.readline(), 15)
        parts = line.decode("latin1").split()
        while (h := await asyncio.wait_for(cr.readline(), 15)) not in (b"\r\n", b"\n", b""):
            pass
        if len(parts) < 2 or parts[0] != "CONNECT":
            cw.write(b"HTTP/1.1 405 Method Not Allowed\r\n\r\n")
            log(event="deny", reason="method", request=" ".join(parts[:2]))
            return
        host, _, port = parts[1].rpartition(":")
        host = host.lower()
        if host not in ALLOW or port != "443":
            cw.write(b"HTTP/1.1 403 Forbidden\r\n\r\n")
            log(event="deny", host=host, port=port)
            return
        ur, uw = await asyncio.wait_for(asyncio.open_connection(host, 443), 15)
        cw.write(b"HTTP/1.1 200 Connection established\r\n\r\n")
        await cw.drain()
        log(event="allow", host=host)
        await asyncio.gather(pipe(cr, uw), pipe(ur, cw))
    except Exception as e:
        log(event="error", error=type(e).__name__)
    finally:
        try:
            cw.close()
        except Exception:
            pass


async def main():
    srv = await asyncio.start_server(handle, "0.0.0.0", 3128)
    log(event="listening", allow=sorted(ALLOW))
    async with srv:
        await srv.serve_forever()


asyncio.run(main())
