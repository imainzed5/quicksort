# Makes assets/quicksort.ico from the drawings in this folder.
#
#   python assets/icon/make_ico.py
#
# quicksort.svg is the icon itself, used from 40 px up. The small sizes are
# drawn again by hand, one unit to a pixel, so their edges land on whole
# pixels: quicksort-32.svg, -24, -20 and -16. Microsoft Edge draws each one at
# its exact size (headless, nothing opens), and Pillow writes the .ico with
# every size as a PNG.
import io, pathlib, shutil, struct, subprocess, tempfile
from PIL import Image

HERE = pathlib.Path(__file__).resolve().parent
OUT = HERE.parent / "quicksort.ico"
SIZES = [256, 128, 96, 64, 48, 40, 32, 24, 20, 16]
GAP = 8


def drawing(size):
    small = HERE / f"quicksort-{size}.svg"
    return small if small.exists() else HERE / "quicksort.svg"


def edge():
    for root in [r"C:\Program Files (x86)", r"C:\Program Files"]:
        path = pathlib.Path(root) / "Microsoft/Edge/Application/msedge.exe"
        if path.exists():
            return str(path)
    raise SystemExit("Microsoft Edge wasn't found")


def render(work):
    # Every size side by side on a transparent page, in one screenshot.
    x, imgs = 0, []
    for s in SIZES:
        imgs.append(f'<img src="{drawing(s).as_uri()}" width="{s}" height="{s}" style="position:absolute;top:0;left:{x}px">')
        x += s + GAP
    page = work / "sizes.html"
    page.write_text("<!DOCTYPE html><html><body style='margin:0;background:transparent'>" + "".join(imgs) + "</body></html>", encoding="utf-8")
    shot = work / "sizes.png"
    subprocess.run([edge(), "--headless=new", "--disable-gpu", "--hide-scrollbars", "--force-device-scale-factor=1",
                    f"--user-data-dir={work / 'profile'}", "--default-background-color=00000000",
                    f"--window-size={x},{SIZES[0]}", f"--screenshot={shot}", page.as_uri()],
                   check=True, timeout=120, capture_output=True)
    sheet = Image.open(shot).convert("RGBA")
    if sheet.getpixel((sheet.width - 1, sheet.height - 1))[3] != 0:
        raise SystemExit("Edge didn't draw a transparent background")
    frames, x = {}, 0
    for s in SIZES:
        frames[s] = sheet.crop((x, 0, x + s, s))
        x += s + GAP
    return frames


def write_ico(frames):
    pngs = []
    for s in sorted(frames):
        buf = io.BytesIO()
        frames[s].save(buf, "PNG", optimize=True)
        pngs.append((s, buf.getvalue()))
    entries, blobs, offset = b"", b"", 6 + 16 * len(pngs)
    for s, data in pngs:
        dim = 0 if s >= 256 else s  # 0 stands for 256
        entries += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(data), offset)
        blobs += data
        offset += len(data)
    OUT.write_bytes(struct.pack("<HHH", 0, 1, len(pngs)) + entries + blobs)
    print(f"wrote {OUT} ({offset} bytes, {len(pngs)} sizes)")


work = pathlib.Path(tempfile.mkdtemp(prefix="quicksort-icon-"))
try:
    write_ico(render(work))
finally:
    shutil.rmtree(work, ignore_errors=True)
