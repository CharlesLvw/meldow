"""Build the four synthetic 1500x940 videos with Pillow and FFmpeg (libx264)."""
import hashlib
import json
import re
import subprocess
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

OUT = Path(__file__).resolve().parent
W, H, N = 1500, 940, 60
COLOURS = [(212, 43, 51), (29, 191, 81), (39, 88, 217), (239, 206, 29)]
START = b'\0\0\0\1'


def frames(j):
    dark = j in (1, 3)
    bg = '#0e1827' if dark else '#fafcfe'
    fg = '#e9f1ff' if dark else '#13263b'
    muted = '#adc1dc' if dark else '#49657b'
    grid = '#284056' if dark else '#cbd8e2'
    accent = '#85e8db' if dark else '#10665b'
    panel = '#152337' if dark else '#f4f8fa'
    bold = ImageFont.load_default(size=26)
    regular = ImageFont.load_default(size=22)
    sheet = Image.new('RGB', (W, 1088), bg)
    d = ImageDraw.Draw(sheet)
    for i in range(17):
        y = i * 64
        n = (i * 743 + j * 631 + 97) % 10000
        if i % 2 == 0:
            d.rectangle((0, y, W-1, y+63), fill=panel)
        d.line((0, y+63, W-1, y+63), fill=grid)
        d.text((24, y+18), f'0{j+1} / {i+1:03}', font=regular, fill=muted)
        if j == 0:
            for x in (160, 498, 692, 976, 1240):
                d.line((x, y, x, y+63), fill=grid)
            d.text((184, y+16), f'Item {i:03d}  /  Grid sample', font=regular, fill=fg)
            d.text((526, y+16), f'{n/100:.2f}', font=regular, fill=fg)
            d.rectangle((725, y+26, 925, y+37), fill=grid)
            d.rectangle((725, y+26, 741+2*(n%93), y+37), fill=accent)
            d.text((1000, y+16), 'Complete' if i%7 else 'Pending', font=regular, fill=accent)
        elif j == 1:
            d.text((170, y+16), 'const', font=bold, fill='#f0a2d8')
            d.text((260, y+16), f'point{i:03d}', font=regular, fill='#84caff')
            d.text((400, y+16), '= render(', font=regular, fill=fg)
            d.text((542, y+16), f'"frame-{n:04d}",', font=regular, fill='#a6e68d')
            d.text((752, y+16), f'{n:04d});', font=regular, fill='#ffca82')
        elif j == 2:
            d.text((165, y+15), f'Note {i:02d}', font=bold, fill=accent)
            d.text((390, y+16), 'Thin strokes  /  0 O   1 I l   Aa  /  physical pixel test', font=regular, fill=fg)
        else:
            d.text((165, y+17), f'11:{i:02d}:{n%60:02d}.{n%1000:03d}', font=regular, fill=muted)
            d.text((408, y+17), 'INFO' if i%9 else 'WARN', font=bold, fill=accent)
            d.text((553, y+17), f'worker-{i%8:02d}   received item {n:04d}', font=regular, fill=fg)
    card = Image.new('RGB', (W,H), bg)
    d = ImageDraw.Draw(card)
    d.text((28, 32), f'MTW-0{j+1}   /   1500 x 940   /   60 Hz', font=bold, fill=fg)
    # 128 x 28 physical pixels. These colours and coordinates match the
    # synthetic Mac reference at 2x. A second target spans pure black to white.
    for left, ink, paper in ((110,fg,bg), (310,'#000000','#ffffff')):
        d.rectangle((left,800,left+127,827), fill=paper)
        for x in range(left,left+128,2):
            d.line((x,800,x,827), fill=ink)
    d.text((520,799), '1 px  /  0 O   1 I l   Aa', font=regular, fill=muted)
    for t in range(N):
        # Triangular travel, 4 / 6 / 8 / 10 pixels each tick, same as the 2x Mac workload.
        shift = min(t,N-t)*(4+2*j)
        card.paste(sheet.crop((0,shift,W,shift+664)), (0,112))
        d.rectangle((590, 360, 909, 579), fill=COLOURS[j])
        yield card.tobytes()


def encode(j):
    proc = subprocess.Popen([
        'ffmpeg','-hide_banner','-loglevel','error','-f','rawvideo','-pixel_format','rgb24',
        '-video_size',f'{W}x{H}','-framerate','60','-i','pipe:0','-an','-c:v','libx264',
        '-profile:v','baseline','-level:v','4.2','-tune','zerolatency','-preset','veryfast',
        '-vf','scale=out_color_matrix=bt709,format=yuv420p','-colorspace','bt709',
        '-color_primaries','bt709','-color_trc','bt709','-crf','19','-threads','1',
        '-x264-params','keyint=60:min-keyint=60:scenecut=0:aud=1:repeat-headers=1:bframes=0',
        '-f','h264','pipe:1'],stdin=subprocess.PIPE,stdout=subprocess.PIPE)
    # Drain encoded bytes concurrently. The writer never buffers 60 RGB frames.
    import threading
    raw = bytearray()
    thread=threading.Thread(target=lambda: raw.extend(proc.stdout.read()))
    thread.start()
    try:
        for frame in frames(j):
            proc.stdin.write(frame)
    finally:
        proc.stdin.close()
        thread.join()
        if proc.wait():
            raise RuntimeError('ffmpeg encode failed')
    units=[u for u in re.split(b'\x00\x00\x00?\x01',raw) if u and u[0]&31!=6]
    types=[u[0]&31 for u in units]
    assert types[:4]==[9,7,8,5] and types.count(9)==60 and types.count(5)==1
    card=b''.join(START+u for u in units)
    assert card.count(START+b'\x09')==N
    return card


def check(j, path):
    p=subprocess.Popen(['ffmpeg','-hide_banner','-loglevel','error','-threads','1','-i',str(path),
                        '-an','-vf','format=rgb24','-f','rawvideo','pipe:1'],stdout=subprocess.PIPE)
    maxima = [[],[]]
    prev=None
    changed=0
    for n in range(N):
        b=p.stdout.read(W*H*3)
        assert len(b)==W*H*3
        for x in range(726,775,12):
            for y in range(446,495,12):
                off=(y*W+x)*3
                assert max(abs(a-bb) for a,bb in zip(b[off:off+3],COLOURS[j]))<=8
        area=b[W*180*3:W*340*3]
        if prev is not None:
            changed+=sum(abs(x-y)>12 for x,y in zip(area[::512],prev[::512]))>5
        prev=area
        for k,x in enumerate((110,310)):
            rows=[]
            for y in range(804,824):
                offset=((W*y+x+8)*3+1)
                g=b[offset:offset+113*3:3]
                rows.append(sum(abs(a-bb) for a,bb in zip(g,g[1:]))/112)
            maxima[k].append(max(rows))
    assert not p.stdout.read(1) and p.wait()==0 and changed>=55
    assert min(maxima[0])>140 and min(maxima[1])>210
    return dict(slot=j,frames=N,changed=changed,first_stripe=round(maxima[0][0],2),
                minimum_stripe=round(min(maxima[0]),2),minimum_bw=round(min(maxima[1]),2),
                bytes=path.stat().st_size,sha256=hashlib.sha256(path.read_bytes()).hexdigest())


if __name__=='__main__':
    rows=[]
    for j in range(4):
        p=OUT/f'card-{j}.h264'
        p.write_bytes(encode(j))
        rows.append(check(j,p))
        print(rows[-1],flush=True)
    (OUT/'reference.json').write_text(json.dumps(rows,indent=2)+'\n')
