"""One hash for a set of files, by name and content, to compare what one job
hands over with what the next one got.

files-hash.py folder [pattern] [expected]
"""

import hashlib
import sys
from pathlib import Path


def main():
    folder = Path(sys.argv[1])
    pattern = sys.argv[2] if len(sys.argv) > 2 else "**/*"
    lines = []
    for path in folder.glob(pattern):
        if path.is_symlink() or not (path.is_file() or path.is_dir()):
            sys.exit(f"Not a plain file: {path}")
        if path.is_file():
            name = path.relative_to(folder).as_posix()
            lines.append(f"{hashlib.sha256(path.read_bytes()).hexdigest()} {name}\n")
    if not lines:
        sys.exit(f"No files in {folder}")
    lines.sort(key=lambda line: line.split(" ", 1)[1])
    listing = "".join(lines)
    found = hashlib.sha256(listing.encode()).hexdigest()
    print(listing, end="", file=sys.stderr)
    if len(sys.argv) > 3 and found != sys.argv[3]:
        sys.exit(f"These are not the files that were built: {found}, not '{sys.argv[3]}'")
    # Without the carriage return of Windows, which a shell would keep.
    sys.stdout.buffer.write(f"{found}\n".encode())


if __name__ == "__main__":
    main()
