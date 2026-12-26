"""Unix socket to 127.0.0.1:PORT, so the harness can reach a proxy inside the namespace."""
import asyncio
import os
import sys


async def pump(reader, writer):
    try:
        while data := await reader.read(65536):
            writer.write(data)
            await writer.drain()
    except OSError:
        pass
    finally:
        writer.close()


async def main(path, port):
    async def handle(r, w):
        try:
            ur, uw = await asyncio.open_connection("127.0.0.1", port)
        except OSError:
            w.close()
            return
        await asyncio.gather(pump(r, uw), pump(ur, w))

    if os.path.exists(path):
        os.unlink(path)
    server = await asyncio.start_unix_server(handle, path)
    await server.serve_forever()


asyncio.run(main(sys.argv[1], int(sys.argv[2])))
