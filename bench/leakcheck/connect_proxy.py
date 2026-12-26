"""Loopback HTTP CONNECT proxy that logs each requested target. Used by the proxy-variable check."""
import asyncio
import sys


async def pump(r, w):
    try:
        while data := await r.read(65536):
            w.write(data)
            await w.drain()
    except OSError:
        pass
    finally:
        w.close()


async def handle(r, w):
    try:
        head = (await r.readuntil(b"\r\n\r\n")).split(b"\r\n")[0].decode("latin1").split()
        print(" ".join(head[:2]), flush=True)
        if head[0] != "CONNECT":
            w.write(b"HTTP/1.1 501 no\r\n\r\n")
            w.close()
            return
        host, port = head[1].rsplit(":", 1)
        ur, uw = await asyncio.open_connection(host, int(port))
    except (OSError, asyncio.IncompleteReadError, IndexError, ValueError):
        w.close()
        return
    w.write(b"HTTP/1.1 200 ok\r\n\r\n")
    await asyncio.gather(pump(r, uw), pump(ur, w))


async def main():
    server = await asyncio.start_server(handle, "127.0.0.1", int(sys.argv[1]))
    await server.serve_forever()


asyncio.run(main())
