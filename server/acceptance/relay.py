"""A transient TCP relay through docker exec for containers with network=none."""
import asyncio as aio
import itertools
import struct
import sys


async def relay(reader, writer, local):
    peers = {}
    numbers = itertools.count(1)

    async def send(key, payload):
        writer.write(struct.pack('!II', key, len(payload)) + payload)
        await writer.drain()

    async def stream(key, src, dst):
        try:
            while chunk := await src.read(65536):
                await send(key, chunk)
        except ConnectionError:
            pass
        finally:
            if peers.pop(key, None):
                dst.close()
                await send(key, b'')

    async def accept(src, dst):
        key = next(numbers)
        peers[key] = dst
        await stream(key, src, dst)

    if local:
        server = await aio.start_server(accept, '127.0.0.1', 0)
        print(server.sockets[0].getsockname()[1], flush=True)
    try:
        while True:
            key, size = struct.unpack('!II', await reader.readexactly(8))
            if not size:
                if dst := peers.pop(key, None):
                    dst.close()
                continue
            data = await reader.readexactly(size)
            if key not in peers and not local:
                try:
                    src, peers[key] = await aio.open_connection('127.0.0.1', 5700)
                except OSError:
                    await send(key, b'')
                    continue
                aio.create_task(stream(key, src, peers[key]))
            if key in peers:
                peers[key].write(data)
    except aio.IncompleteReadError:
        pass


async def main():
    if len(sys.argv) > 1:
        child = await aio.create_subprocess_exec(
            'docker',
            '--context',
            'desktop-linux',
            'exec',
            '-i',
            sys.argv[1],
            'python3',
            '-u',
            '-c',
            open(__file__).read(),
            stdin=aio.subprocess.PIPE,
            stdout=aio.subprocess.PIPE,
        )
        await relay(child.stdout, child.stdin, True)
    else:
        loop = aio.get_running_loop()
        reader = aio.StreamReader()
        await loop.connect_read_pipe(lambda: aio.StreamReaderProtocol(reader), sys.stdin)
        transport, proto = await loop.connect_write_pipe(aio.streams.FlowControlMixin, sys.stdout)
        await relay(reader, aio.StreamWriter(transport, proto, None, loop), False)


aio.run(main())
