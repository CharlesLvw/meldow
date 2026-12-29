import { useEffect, useRef, useState } from 'react';
import { Button, Dialog, DropdownMenu, Icon, MenuItem, Tooltip, toast, type DialogProps } from 'oink-ui';
import { ApiFailure, api } from '../api/client';
import { agent } from '../api/store';
import type { PermissionItem } from '../api/types';
import type { Device } from '../devices/types';
import { currentLanguage, problemText, tr } from '../i18n';
import { deviceLabel } from '../workspace/labels';
import { windowShare } from './api';
import { shareErrorText } from './errors';
import type { SharedWindow, WindowRect } from './types';
import type { useDisplayWorkspace } from './useDisplayWorkspace';
import './independent-windows.css';

type Control = ReturnType<typeof useDisplayWorkspace>['independent'];

function WindowsIcon() {
  return <svg className="mw-extend-icon" viewBox="0 0 20 20" fill="none" stroke="currentColor"
    strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" aria-hidden>
    <path d="M5.5 12.5H4A1.5 1.5 0 0 1 2.5 11V4.5A1.5 1.5 0 0 1 4 3h8a1.5 1.5 0 0 1 1.5 1.5V6"/>
    <rect x="6.5" y="7.5" width="11" height="9.5" rx="1.5"/><path d="M7 10.5h10"/>
  </svg>;
}

export function IndependentAction({ control, devices }: { control: Control; devices: Device[] }) {
  const { peers, select, host, sent, issue } = control;
  if (issue) return <Tooltip interactive={false} content={issue}>
    <button className="mw-extend mw-windows" type="button" data-unavailable="" aria-label={tr('独立窗口')}
      aria-description={issue} onClick={() => toast.info({ id: 'independent-unavailable', title: issue })}>
      <WindowsIcon/><span>{tr('独立窗口')}</span>
    </button>
  </Tooltip>;
  if (!peers.length) return null;
  const choose = peers.length > 1;
  const label = host ? tr('管理独立窗口') : tr('独立窗口');
  const button = <button className="mw-extend mw-windows" type="button" data-live={host ? '' : undefined}
    aria-label={label} onClick={choose ? undefined : () => select(peers[0])}>
    <WindowsIcon/><span>{tr('独立窗口')}</span>
    {host && <b>{sent.length}/4</b>}
    {choose && <Icon name="chevron-down"/>}
  </button>;
  if (choose) return <DropdownMenu placement="bottom-end" matchTriggerWidth={false} trigger={button}>
    {peers.map(id => <MenuItem key={id} icon={<WindowsIcon/>} onSelect={() => select(id)}>
      {tr('在「{0}」上使用独立窗口', deviceLabel(devices, id))}
    </MenuItem>)}
  </DropdownMenu>;
  return <Tooltip interactive={false} content={tr('在「{0}」上使用独立窗口', deviceLabel(devices, peers[0]))}>
    {button}
  </Tooltip>;
}

// Quartz coordinates have their origin at the main display's top-left.
// Avoid guessing the edge in arrangements where neither axis crosses the origin.
function position(rect: WindowRect) {
  const { x, y, width, height } = rect;
  if (y <= 0 && y + height > 0) {
    if (x + width <= 0) return tr('虚拟屏在 Mac 主屏左侧。');
    if (x > 0) return tr('虚拟屏在 Mac 主屏右侧。');
  }
  if (x <= 0 && x + width > 0) {
    if (y + height <= 0) return tr('虚拟屏在 Mac 主屏上方。');
    if (y > 0) return tr('虚拟屏在 Mac 主屏下方。');
  }
  return '';
}

const windowKey = (win: SharedWindow) => win.pid + ':' + win.id;
function describe(error: unknown) {
  if (error instanceof ApiFailure && error.detail) return shareErrorText(error.detail);
  return problemText(error instanceof ApiFailure ? error.problem.code : 'unavailable');
}

function name(win: SharedWindow) {
  return win.title.trim() || win.app_name.trim() || tr('未命名窗口');
}

function WindowLabel({ win }: { win: SharedWindow }) {
  const title = name(win);
  return <div className="iw-label">
    <bdi title={title}>{title}</bdi>
    {win.app_name && win.app_name !== title && <bdi>{win.app_name}</bdi>}
  </div>;
}

export function IndependentDialog({ control, peer, devices, permissions, container }: {
  control: Control; peer: string; devices: Device[]; permissions: readonly PermissionItem[]; container: HTMLElement | null;
}) {
  const { host, sent, select } = control;
  const [windows, setWindows] = useState<SharedWindow[] | null>(null);
  const [listError, setListError] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const running = useRef(false);
  const [revision, setRevision] = useState(0);
  const close = () => select(null);
  const connected = host?.state === 'ready';
  const atLimit = sent.length >= 4;
  const waiting = sent.some(s => s.state === 'connecting');
  const allowed = (kind: PermissionItem['kind']) =>
    !permissions.some(p => p.kind === kind && p.state !== 'Granted' && p.state !== 'NotApplicable');
  const missing = !allowed('accessibility') ? 'accessibility' : !allowed('screen_recording') ? 'screen_recording' : null;
  const shown = new Set(sent.map(s => windowKey(s.source_window)));
  const available = windows?.filter(w => !shown.has(windowKey(w)));

  useEffect(() => {
    if (!host) return;
    return agent.onEvent(event => {
      if (event.type !== 'window_share') return;
      const session = event.data.session;
      if (session.peer !== peer || session.display || session.direction !== 'source') return;
      if (session.id === host.id && session.state === 'ready' && session.error) {
        setError(shareErrorText(session.error));
      } else if (session.id !== host.id && session.state === 'ready') {
        setError(null);
      }
    });
  }, [host?.id, peer]);

  // Enumerate only in this Mac's open manager. The receiver sees only sent windows.
  useEffect(() => {
    if (!connected || missing || atLimit) return;
    let active = true;
    setListError(null);
    void windowShare.independentWindows().then(list => {
      if (active) setWindows(list);
    }).catch(reason => {
      if (active) setListError(describe(reason));
    });
    return () => { active = false; };
  }, [connected, host?.id, missing, atLimit, revision]);

  useEffect(() => {
    const refresh = () => {
      setRevision(r => r + 1);
      if (missing) void agent.query('permissions', api.permissions).catch(() => {});
    };
    window.addEventListener('focus', refresh);
    return () => window.removeEventListener('focus', refresh);
  }, [missing]);

  const run = async (action: string, operation: () => Promise<unknown>) => {
    if (running.current) return;
    running.current = true;
    setBusy(action);
    setError(null);
    try {
      await operation();
    } catch (reason) {
      setError(describe(reason));
      if (reason instanceof ApiFailure && /^(accessibility_required|screen_recording_permission_required)/.test(reason.detail ?? '')) {
        void agent.query('permissions', api.permissions).catch(() => {});
      }
    } finally {
      setBusy(null);
      running.current = false;
    }
  };
  const grant = () => {
    if (missing) void run('grant', async () => {
      await api.requestPermission(missing);
      await agent.query('permissions', api.permissions);
    });
  };
  const hint = atLimit ? tr('已共享 4 个窗口。请先送回一个窗口。')
    : connected && host
    ? [position(host.geometry.rect), tr('拖住窗口标题栏，移到新增的虚拟屏上松开，或从下方选择窗口。')]
      .filter(Boolean).join(currentLanguage() === 'en' ? ' ' : '')
    : tr('开启后，这台 Mac 会增加一块虚拟屏。拖到那里的窗口将在「{0}」上独立显示，并可用对方的键鼠操作。', deviceLabel(devices, peer));
  return <Dialog {...({ contained: true } as Partial<DialogProps>)} open container={container}
    size={490} align="start" dismissible={!busy} onOpenChange={open => { if (!open && !running.current) close(); }}
    title={tr('在「{0}」上使用独立窗口', deviceLabel(devices, peer))} description={hint}
    actions={<>
      {host && <Button disabled={!!busy} loading={busy === 'stop'} onClick={() => void run('stop', async () => {
        await windowShare.stop(host.id);
        close();
      })}>{sent.length ? tr('停止并全部送回') : tr('停止独立窗口')}</Button>}
      {!host && <Button disabled={!!busy} onClick={close}>{tr('取消')}</Button>}
      {missing ? <Button variant="accent" disabled={!!busy} loading={busy === 'grant'} onClick={grant}>{tr('前往授权')}</Button>
        : host ? <Button variant="accent" disabled={!!busy} onClick={close}>{tr('完成')}</Button>
        : <Button variant="accent" disabled={!!busy} loading={busy === 'start'}
          onClick={() => void run('start', () => windowShare.independentStart(peer))}>{tr('开启独立窗口')}</Button>}
    </>}>
    <div className="iw-manager">
      {missing && <p role="status">{missing === 'accessibility'
        ? tr('独立窗口需要键鼠控制权限。') : tr('独立窗口需要屏幕录制权限。')}</p>}
      {!connected && <p>{tr('最多同时发送 4 个窗口。在对方电脑上关闭独立窗口，原窗口会回到这台 Mac。')}</p>}
      {host && !connected && <p role="status">{tr('正在连接')}</p>}
      {error && <p role="alert">{error}</p>}
      {connected && <>
        <section>
          <h3>{tr('正在共享的窗口')}<span aria-live="polite">{sent.length} / 4</span></h3>
          {sent.map(s => <div className="iw-row" key={s.id}>
            <WindowLabel win={s.source_window}/>
            {s.state === 'connecting' && <span role="status">{tr('正在连接')}</span>}
            <Button size="sm" disabled={!!busy} loading={busy === s.id}
              aria-label={tr('将「{0}」送回 Mac', name(s.source_window))}
              onClick={() => void run(s.id, () => windowShare.stop(s.id))}>{tr('送回 Mac')}</Button>
          </div>)}
        </section>
        {!atLimit && !missing && <section>
          <h3>{tr('可发送的窗口')}<Button size="sm" variant="ghost" onClick={() => setRevision(r => r + 1)}>{tr('刷新')}</Button></h3>
          {listError ? <p role="alert">{tr('无法更新窗口列表')} · {listError}</p>
            : !available ? <p role="status">{tr('正在查找窗口…')}</p>
            : available.length === 0 ? <p>{tr('在 Mac 上打开要发送的窗口，然后刷新列表。')}</p>
            : <div className="iw-list">{available.map(w => <div className="iw-row" key={windowKey(w)}>
              <WindowLabel win={w}/>
              <Button size="sm" disabled={!!busy || waiting} loading={busy === windowKey(w)}
                aria-label={tr('发送「{0}」', name(w))}
                onClick={() => void run(windowKey(w), () => windowShare.independentSend(peer, w))}>{tr('发送')}</Button>
            </div>)}</div>}
        </section>}
      </>}
    </div>
  </Dialog>;
}
