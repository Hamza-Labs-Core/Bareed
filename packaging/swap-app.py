"""Exchange the app inside a finished setup program, for example for its signed
copy. Nothing is built, and nothing of the setup or the app runs.

swap-app.py Setup.exe payload.tgz app-folder New.exe [least-room]

`cargo xtask setup windows-x64` builds Setup.exe with payload.tgz in it, which
ends in zeros that no reader of the archive looks at. The new archive has the
same files, with those of app-folder in place of the old ones. It takes the place
of the old one and is filled up with zeros to the same length, so nothing else in
the program moves. Fails when less than least-room bytes stay free.
"""

import gzip
import io
import sys
import tarfile
import zlib
from pathlib import Path

REPLACED = ("Bareed.exe", "BareedUninstall.exe")


def files(archive):
    """The files in an archive, which may have zeros after it."""
    unpacked = zlib.decompressobj(wbits=31).decompress(archive)
    with tarfile.open(fileobj=io.BytesIO(unpacked), mode="r:") as tar:
        entries = tar.getmembers()
        strange = [e.name for e in entries if not e.isfile()]
        if strange:
            sys.exit(f"Not only files in the archive: {strange}")
        return [(e, tar.extractfile(e).read()) for e in entries]


def main():
    setup, payload, folder, result = map(Path, sys.argv[1:5])
    least = int(sys.argv[5]) if len(sys.argv) > 5 else 0
    program, old = setup.read_bytes(), payload.read_bytes()
    at = program.find(old)
    if len(old) < 1024 or at < 0 or program.find(old, at + 1) >= 0:
        sys.exit(f"{payload.name} is not in {setup.name} exactly once")

    entries = files(old)
    new = {f"app/{name}": (folder / name).read_bytes() for name in REPLACED}
    if [e.name for e, _ in entries if e.name in new] != list(new):
        sys.exit(f"{payload.name} does not have {', '.join(new)}")
    entries = [(entry, new.get(entry.name, data)) for entry, data in entries]

    packed = io.BytesIO()
    # The setup of a release is the same for the same files: no time in it.
    with gzip.GzipFile(fileobj=packed, mode="wb", compresslevel=9, mtime=0) as zipped:
        with tarfile.open(fileobj=zipped, mode="w", format=tarfile.GNU_FORMAT) as tar:
            for entry, data in entries:
                entry.size = len(data)
                tar.addfile(entry, io.BytesIO(data))
    packed = packed.getvalue()
    room = len(old) - len(packed)
    used = len(old.rstrip(b"\0"))
    print(f"The app takes {len(packed)} bytes instead of {used}; {room} of {len(old)} are free")
    if room < least:
        sys.exit(f"At least {least} bytes must be free: raise ROOM in xtask/src/main.rs")

    program = program[:at] + packed + bytes(room) + program[at + len(old):]
    result.parent.mkdir(parents=True, exist_ok=True)
    result.write_bytes(program)
    # What was written is what gets installed.
    written = result.read_bytes()
    if len(written) != setup.stat().st_size or [
        (e.name, data) for e, data in files(written[at : at + len(old)])
    ] != [(e.name, data) for e, data in entries]:
        sys.exit(f"{result.name} does not have the new app")
    print(f"{result.name} has the new app, {len(written)} bytes")


if __name__ == "__main__":
    main()
