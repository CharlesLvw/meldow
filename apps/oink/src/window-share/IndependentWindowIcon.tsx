import { useEffect, useRef, useState } from 'react';
import { useVisible } from '../window/useVisible';
import { windowShare } from './api';
import type { SharedWindow } from './types';

const BATCH_SIZE = 8;

/** Cache app icons for this picker only. Look them up by local window and process IDs. */
export function createIconLoader() {
  const icons = new Map<number, Promise<string | undefined>>();
  const pending: { win: SharedWindow; resolve: (src?: string) => void }[] = [];
  let scheduled = false;

  const load = async () => {
    while (pending.length) {
      const batch = pending.splice(0, BATCH_SIZE);
      const result = await windowShare.independentWindowIcons(batch.map(item => item.win)).catch(() => []);
      for (const { win, resolve } of batch) {
        const png = result?.find(icon => icon.pid === win.pid && icon.id === win.id)?.png_base64;
        if (!png) icons.delete(win.pid);
        resolve(png ? 'data:image/png;base64,' + png : undefined);
      }
    }
    scheduled = false;
  };
  return (win: SharedWindow) => {
    let icon = icons.get(win.pid);
    if (!icon) {
      icon = new Promise<string | undefined>(resolve => pending.push({ win, resolve }));
      icons.set(win.pid, icon);
      if (!scheduled) {
        scheduled = true;
        queueMicrotask(() => { void load(); });
      }
    }
    return icon;
  };
}

export function IndependentWindowIcon({ win, load }: {
  win: SharedWindow; load: ReturnType<typeof createIconLoader>;
}) {
  const ref = useRef<HTMLSpanElement>(null);
  const [src, setSrc] = useState<string | null>();
  const visible = useVisible(ref, src === undefined);
  useEffect(() => {
    if (!visible) return;
    let active = true;
    void load(win).then(icon => { if (active) setSrc(icon ?? null); });
    return () => { active = false; };
  }, [visible, win.id, win.pid, load]);
  return <span ref={ref} className="iw-icon" aria-hidden>
    {src ? <img src={src} alt="" onError={() => setSrc(null)}/>
      : <svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5">
        <rect x="3" y="4" width="18" height="16" rx="3"/><path d="M3 9h18M6 6.5h1m2 0h1"/>
      </svg>}
  </span>;
}
