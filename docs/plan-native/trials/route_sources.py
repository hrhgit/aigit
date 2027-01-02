"""Read one pair of immutable, ordinary-file fixtures from aigit-git."""

import io
from pathlib import PurePosixPath
import subprocess
import tarfile


def read_pair(program, commit, before, after):
    data = subprocess.check_output([program, commit, *before, '--', *after])
    sides = {'before': {}, 'new': {}}
    with tarfile.open(fileobj=io.BytesIO(data), mode='r:') as archive:
        for member in archive:
            side, _, path = member.name.partition('/')
            relative = PurePosixPath(path)
            if not member.isfile() or not path or relative.is_absolute() or '..' in relative.parts:
                raise ValueError(member.name)
            sides[side][path] = archive.extractfile(member).read()
    return sides['before'], sides['new']


def write_files(root, files, paths=None):
    if paths is None:
        paths = files.keys()
    for path in paths:
        destination = root / path
        if path in files:
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes(files[path])
        else:
            destination.unlink(missing_ok=True)
