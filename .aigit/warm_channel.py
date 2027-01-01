"""Local compiler and linker messages. Only live for one build."""

import os


def receive(stream):
    # Both sides prefix the raw payload with its length. This preserves empty
    # arguments, newlines, non-UTF8 paths and names such as CARGO_BIN_EXE_a-b.
    with stream.makefile('rb') as source:
        header = source.read(8)
        if not header:
            return None  # A failed compiler exits without publishing.
        size = int.from_bytes(header, 'big')
        data = source.read(size)
        if len(header) != 8 or len(data) != size:
            raise ValueError('incomplete compiler request')
        return data


def send(stream, data):
    stream.sendall(len(data).to_bytes(8, 'big') + data)


def request(stream):
    data = receive(stream)
    if not data or not data.endswith(b'\0'):
        raise ValueError('incomplete tool invocation')
    cwd, parent, count, *fields = os.fsdecode(data[:-1]).split('\0')
    count = int(count)
    env = dict(value.split('=', 1) for value in fields[count:])
    return cwd, int(parent), fields[:count], env
