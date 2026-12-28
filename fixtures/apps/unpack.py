"""Decompress ARCHIVE in TEMP_DIR before replacing the contents of OUTPUT."""
import gzip
import shutil
import sys
import tempfile


def unpack(archive, temp_dir, output):
    # Validate the entire stream (including its CRC) before opening the destination.
    with tempfile.TemporaryFile(dir=temp_dir) as staged:
        with gzip.open(archive, 'rb') as source:
            shutil.copyfileobj(source, staged)
        size = staged.tell()
        staged.seek(0)
        with open(output, 'wb') as dest:
            shutil.copyfileobj(staged, dest)
    print(f'unpacked {size} bytes')


if __name__ == '__main__':
    if len(sys.argv) != 4:
        sys.exit('usage: unpack.py ARCHIVE TEMP_DIR OUTPUT')
    try:
        unpack(*sys.argv[1:])
    except (OSError, EOFError) as error:
        sys.exit(f'unpack: {error}')
