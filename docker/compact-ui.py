"""Store one representation of matching UI assets in the Rust image."""

from pathlib import Path
import sys
import zlib

root = Path(sys.argv[1]).resolve(strict=True)
for packed in root.rglob("*.gz"):
    plain = packed.with_suffix("")
    if plain.suffix not in (".js", ".css") or not plain.is_file():
        continue
    if packed.is_symlink() or plain.is_symlink() or not packed.resolve().is_relative_to(root):
        raise ValueError(f"Unsafe UI asset: {packed}")
    size = plain.stat().st_size
    if not 0 < size <= 32 * 1024 * 1024:
        continue
    # Accept a single complete gzip member. The server can then use ISIZE
    # for identity HEAD and stream identity GET without buffering the asset.
    decoder = zlib.decompressobj(16 + zlib.MAX_WBITS)
    content = decoder.decompress(packed.read_bytes(), size + 1)
    if not decoder.eof or decoder.unused_data or content != plain.read_bytes():
        raise ValueError(f"UI gzip mismatch: {packed}")
    plain.unlink()
