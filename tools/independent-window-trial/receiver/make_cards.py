"""Generate four self-contained Annex-B fixtures. Requires ffmpeg with libx264."""
from pathlib import Path
import re
import subprocess

HERE = Path(__file__).resolve().parent
WIDTH, HEIGHT, FRAMES = 640, 360, 60
COLOURS = [(212, 43, 51), (29, 191, 81), (39, 88, 217), (239, 206, 29)]


def build(slot, colour):
    # The centre of every card is constant for the Win32 pixel probe. Bright
    # marks identify the slot; the moving bar exercises decoder presentation.
    raw = bytearray()
    for n in range(FRAMES):
        rgb = bytearray(bytes(colour) * WIDTH * HEIGHT)

        def box(x, y, w, h, value):
            line = bytes((value, value, value)) * w
            for row in range(y, y + h):
                index = (row * WIDTH + x) * 3
                rgb[index : index + 3 * w] = line

        for mark in range(slot + 1):
            box(24 + 32 * mark, 16, 22, 30, 250)
        box(16, HEIGHT - 47, WIDTH - 32, 26, 35)
        box(20 + ((n * 9 + slot * 102) % 540), HEIGHT - 44, 48, 20, 244)
        raw.extend(rgb)
    result = subprocess.run([
        'ffmpeg', '-hide_banner', '-loglevel', 'error', '-f', 'rawvideo',
        '-pixel_format', 'rgb24', '-video_size', f'{WIDTH}x{HEIGHT}',
        '-framerate', '60', '-i', 'pipe:0', '-an', '-c:v', 'libx264',
        '-profile:v', 'baseline', '-level:v', '3.1', '-tune', 'zerolatency',
        '-preset', 'veryfast', '-vf', 'scale=out_color_matrix=bt709,format=yuv420p',
        '-colorspace', 'bt709', '-color_primaries', 'bt709', '-color_trc', 'bt709',
        '-threads', '1', '-x264-params', 'keyint=60:min-keyint=60:scenecut=0:aud=1:repeat-headers=1:bframes=0',
        '-f', 'h264', 'pipe:1'
    ], input=raw, stdout=subprocess.PIPE, check=True)
    # Static encoder metadata is unnecessary, and some packetizers expect all
    # start codes to have the same width.
    chunks = [nal for nal in re.split(b'\x00\x00\x00?\x01', result.stdout) if nal and nal[0] & 31 != 6]
    assert [nal[0] & 31 for nal in chunks[:4]] == [9, 7, 8, 5]
    assert sum(nal[0] & 31 == 9 for nal in chunks) == FRAMES
    data = b''.join(b'\x00\x00\x00\x01' + nal for nal in chunks)
    path = HERE / f'card-{slot}.h264'
    path.write_bytes(data)
    check = subprocess.run([
        'ffmpeg', '-hide_banner', '-loglevel', 'error', '-i', str(path), '-an',
        '-vf', 'crop=8:8:316:176,format=rgb24', '-f', 'rawvideo', 'pipe:1'
    ], stdout=subprocess.PIPE, check=True)
    assert len(check.stdout) == 8 * 8 * 3 * FRAMES
    assert all(max(abs(a-b) for a,b in zip(check.stdout[i:i+3], colour)) < 8 for i in range(0,len(check.stdout),3))
    print(f'{path.name} {len(data)} bytes, {FRAMES} centre colours checked')


if __name__ == '__main__':
    for index, rgb in enumerate(COLOURS):
        build(index, rgb)
