// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeAll, beforeEach, expect, it, vi } from 'vitest';
import { StrictMode } from 'react';
import { OinkProvider, toast } from 'oink-ui';
import { api } from '../api/client';
import { agent } from '../api/store';
import { transport } from '../api/transport';
import type { PermissionItem } from '../api/types';
import type { Device } from '../devices/types';
import { setLanguage, tr } from '../i18n';
import { DisplayAction } from '../workspace/Workspace';
import { windowShare } from './api';
import { IndependentAction, IndependentDialog } from './IndependentWindows';
import type { SharedWindow, WindowSession } from './types';
import { useDisplayWorkspace } from './useDisplayWorkspace';

const mac = { id: 'a'.repeat(64), group: 'self', os: 'mac', name: 'Local' } as Device;
const pc = { id: 'b'.repeat(64), group: 'online', os: 'win', name: 'Studio' } as Device;
const peerMac = { ...mac, id: 'd'.repeat(64), group: 'online' as const, name: 'Laptop' };
const rect = { x: 1440, y: 0, width: 1920, height: 1080 };
const choices = [1, 2, 3, 4, 5].map((id): SharedWindow => ({ id, pid: 100 + id, rect,
  app_name: 'Editor', title: 'Notes ' + id }));
const host: WindowSession = {
  id: 'a'.repeat(32), direction: 'source', display: false, state: 'ready', peer: pc.id,
  source_window: { id: 0xffffffff, pid: 20, title: 'Independent windows', app_name: 'Mac', rect },
  geometry: { rect, width: 3840, height: 2160, revision: 1 }, offer_sdp: null, error: null,
};
const item = (win: SharedWindow) => ({ ...host, id: String(win.id).repeat(32), source_window: win });
const publish = (session: WindowSession) => agent.receive({ type: 'window_share', data: { session } });

function Workspace({ devices = [mac, pc], platform = 'mac', permissions = [], testBuild = false }: {
  devices?: Device[]; platform?: 'mac' | 'win'; permissions?: PermissionItem[]; testBuild?: boolean;
}) {
  const display = useDisplayWorkspace(true, platform, devices, permissions, testBuild);
  const control = display.independent;
  return <OinkProvider defaultMotion="reduced">
    <IndependentAction control={control} devices={devices}/>
    {!control.busy && <DisplayAction display={display} devices={devices}/>}
    {control.selected && <IndependentDialog control={control} peer={control.selected}
      devices={devices} permissions={permissions} container={null}/>}
  </OinkProvider>;
}

beforeAll(() => {
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  Object.defineProperty(window, 'matchMedia', { value: () => ({ matches: true, addEventListener() {}, removeEventListener() {} }) });
});
beforeEach(() => {
  setLanguage('en');
  vi.spyOn(windowShare, 'directions').mockResolvedValue([{ peer: pc.id, give: { state: 'available' }, show: { state: 'not_offered' } }]);
  vi.spyOn(windowShare, 'access').mockResolvedValue([]);
  vi.spyOn(windowShare, 'sessions').mockResolvedValue([]);
  vi.spyOn(windowShare, 'start').mockResolvedValue({ ...host, display: true });
  vi.spyOn(windowShare, 'independentPeers').mockResolvedValue([pc.id]);
  vi.spyOn(windowShare, 'independentStart').mockImplementation(async peer => {
    const started = { ...host, peer };
    publish(started);
    return started;
  });
  vi.spyOn(windowShare, 'independentWindows').mockResolvedValue(choices);
  vi.spyOn(windowShare, 'independentWindowIcons').mockResolvedValue([]);
  vi.spyOn(windowShare, 'independentSend').mockImplementation(async (peer, win) => { publish({ ...item(win), peer }); return null; });
  vi.spyOn(windowShare, 'stop').mockImplementation(async id => {
    const affected = id === host.id ? [...choices.map(item), host] : choices.map(item).filter(s => s.id === id);
    for (const s of affected) publish({ ...s, state: 'closed' });
    return null;
  });
  vi.spyOn(agent, 'refresh').mockResolvedValue(undefined);
});
afterEach(() => { cleanup(); toast.dismiss(); agent.reset(); vi.restoreAllMocks(); setLanguage('en'); });
const click = async (name: string) => fireEvent.click(await screen.findByRole('button', { name }));

it.each([
  { language: 'en', target: pc }, { language: 'zh-Hans', target: pc },
  { language: 'en', target: peerMac }, { language: 'zh-Hans', target: peerMac },
] as const)('opens directly and sends five windows to $target.os before returning each one in $language', async ({ language, target }) => {
  setLanguage(language);
  vi.mocked(windowShare.independentPeers).mockResolvedValue([target.id]);
  render(<Workspace devices={[mac, target]} testBuild/>);
  await click(tr('独立窗口'));
  await screen.findByRole('button', { name: tr('发送「{0}」', choices[0].title) });
  expect(windowShare.independentSend).not.toHaveBeenCalled();
  expect(windowShare.independentStart).toHaveBeenCalledExactlyOnceWith(target.id);
  expect(windowShare.start).not.toHaveBeenCalled();
  for (const win of choices.slice(0, 4)) {
    await click(tr('发送「{0}」', win.title));
    expect(windowShare.independentSend).toHaveBeenLastCalledWith(target.id, win);
  }
  await click(tr('发送「{0}」', 'Notes 5'));
  expect(windowShare.independentSend).toHaveBeenCalledTimes(5);
  expect(await screen.findByRole('button', { name: tr('将「{0}」送回 Mac', 'Notes 5') })).toBeTruthy();
  expect(screen.getByRole('button', { name: tr('管理独立窗口'), hidden: true }).textContent).not.toContain('/4');
  await click(tr('将「{0}」送回 Mac', 'Notes 2'));
  expect(windowShare.stop).toHaveBeenCalledExactlyOnceWith(item(choices[1]).id);
  await click(tr('发送「{0}」', 'Notes 2'));
  await click(tr('完成'));
  expect(windowShare.stop).toHaveBeenCalledTimes(1);
  await click(tr('管理独立窗口'));
  expect(windowShare.independentStart).toHaveBeenCalledTimes(1);
  await click(tr('停止并全部送回'));
  expect(windowShare.stop).toHaveBeenLastCalledWith(host.id);
  await click(tr('独立窗口'));
  await screen.findByRole('button', { name: tr('发送「{0}」', choices[0].title) });
  expect(windowShare.independentStart).toHaveBeenCalledTimes(2);
});

it('adopts dragged windows and waits for the initial media handshake before sending more', async () => {
  vi.mocked(windowShare.sessions).mockResolvedValue([host]);
  render(<Workspace/>);
  await click('Manage windows');
  const moved = item(choices[2]);
  act(() => publish({ ...moved, state: 'connecting' }));
  expect((await screen.findByRole('button', { name: 'Send Notes 1' })).hasAttribute('disabled')).toBe(true);
  expect(screen.queryByRole('button', { name: 'Send Notes 3' })).toBeNull();
  act(() => publish(moved));
  await click('Send Notes 1');
  expect(windowShare.independentSend).toHaveBeenCalledExactlyOnceWith(pc.id, choices[0]);
});

it('keeps the host live after a rejected drop, reporting once in the manager or as a notice', async () => {
  const warning = vi.spyOn(toast, 'warning');
  vi.mocked(windowShare.sessions).mockResolvedValue([host]);
  render(<Workspace/>);
  await click('Manage windows');
  await screen.findByRole('button', { name: 'Send Notes 1' });
  const rejected = { ...host, error: 'independent_unavailable: cannot move window' };
  act(() => publish(rejected));
  expect((await screen.findByRole('alert')).textContent).toContain('still open');
  expect(warning).not.toHaveBeenCalled();
  act(() => publish(item(choices[0])));
  expect(screen.queryByRole('alert')).toBeNull();
  await click('Done');
  act(() => publish({ ...host, error: 'independent_limit: unavailable' }));
  expect(warning).toHaveBeenCalledWith(expect.objectContaining({ title: 'Could not send window',
    description: 'The window limit has been reached. Return a window before sending another.' }));
  expect(screen.getByRole('button', { name: 'Manage windows' })).toBeTruthy();
});

it('requires a compatible Windows peer and keeps the existing extended display independent', async () => {
  vi.mocked(windowShare.independentPeers).mockResolvedValue([]);
  render(<Workspace/>);
  await click('Extend display');
  expect(windowShare.start).toHaveBeenCalledExactlyOnceWith(pc.id);
  expect(screen.queryByRole('button', { name: 'Separate windows' })).toBeNull();
  expect(windowShare.independentStart).not.toHaveBeenCalled();
});

it('explains an incompatible Mac in a test build without opening windows, and refreshes after reconnect', async () => {
  const hint = vi.spyOn(toast, 'info');
  vi.mocked(windowShare.independentPeers).mockResolvedValue([]);
  vi.mocked(windowShare.directions).mockResolvedValue([
    { peer: peerMac.id, give: { state: 'available' }, show: { state: 'available' } },
  ]);
  const view = render(<Workspace devices={[mac, peerMac]}/>);
  await screen.findByRole('button', { name: 'Extend display' });
  expect(screen.queryByRole('button', { name: 'Separate windows' })).toBeNull();
  view.rerender(<Workspace devices={[mac, peerMac]} testBuild/>);
  await click('Separate windows');
  expect(hint).toHaveBeenCalledWith(expect.objectContaining({ title: expect.stringContaining('connected directly') }));
  expect(windowShare.independentStart).not.toHaveBeenCalled();
  expect(windowShare.independentWindows).not.toHaveBeenCalled();
  vi.mocked(windowShare.independentPeers).mockResolvedValue([peerMac.id]);
  await act(async () => { window.dispatchEvent(new Event('focus')); });
  await click('Separate windows');
  await screen.findByRole('button', { name: 'Send Notes 1' });
  expect(windowShare.independentStart).toHaveBeenCalledExactlyOnceWith(peerMac.id);
});

it('explains a paused Mac and keeps offline devices out of the target list', async () => {
  const hint = vi.spyOn(toast, 'info');
  const offline = { ...pc, group: 'offline' as const };
  vi.mocked(windowShare.independentPeers).mockResolvedValue([peerMac.id, pc.id]);
  const view = render(<Workspace devices={[{ ...mac, paused: true }, peerMac, offline]} testBuild/>);
  await click('Separate windows');
  expect(hint).toHaveBeenLastCalledWith(expect.objectContaining({ title: expect.stringContaining('Resume sharing on this device') }));
  view.rerender(<Workspace devices={[mac, { ...peerMac, paused: true }, offline]} testBuild/>);
  await click('Separate windows');
  expect(hint).toHaveBeenLastCalledWith(expect.objectContaining({ title: 'Resume sharing on the receiving computer first.' }));
  expect(windowShare.independentStart).not.toHaveBeenCalled();
  view.rerender(<Workspace devices={[mac, peerMac, offline]} testBuild/>);
  await click('Separate windows');
  await screen.findByRole('button', { name: 'Send Notes 1' });
  expect(windowShare.independentStart).toHaveBeenCalledExactlyOnceWith(peerMac.id);
});

it('keeps a receiving Mac out of source mode until its final window closes', async () => {
  const incoming = { ...item(choices[0]), direction: 'viewer' as const, peer: peerMac.id };
  vi.mocked(windowShare.independentPeers).mockResolvedValue([peerMac.id]);
  vi.mocked(windowShare.sessions).mockResolvedValue([incoming]);
  render(<Workspace devices={[mac, peerMac]} testBuild/>);
  await act(async () => {});
  expect(screen.queryByRole('button')).toBeNull();
  expect(windowShare.independentWindows).not.toHaveBeenCalled();
  act(() => publish({ ...incoming, state: 'closed' }));
  await click('Separate windows');
  expect(await screen.findByRole('button', { name: 'Send Notes 1' })).toBeTruthy();
});

it('keeps the test action out of an unpaired workspace', async () => {
  render(<Workspace devices={[mac]} testBuild/>);
  await act(async () => {});
  expect(screen.queryByRole('button', { name: 'Separate windows' })).toBeNull();
  expect(windowShare.independentPeers).not.toHaveBeenCalled();
});

it('respects an existing display and does not offer a second sharing mode', async () => {
  vi.mocked(windowShare.sessions).mockResolvedValue([{ ...host, display: true }]);
  render(<Workspace/>);
  expect(await screen.findByRole('button', { name: /Stop extending/ })).toBeTruthy();
  expect(screen.queryByRole('button', { name: 'Separate windows' })).toBeNull();
});

it('does not let an incoming independent viewer start another display or access the source window list', async () => {
  vi.mocked(windowShare.sessions).mockResolvedValue([{ ...item(choices[0]), direction: 'viewer', peer: mac.id }]);
  render(<Workspace platform="win" devices={[{ ...pc, group: 'self' }, { ...mac, group: 'online' }]}/>);
  await waitFor(() => expect(windowShare.sessions).toHaveBeenCalled());
  expect(screen.queryByRole('button')).toBeNull();
  expect(windowShare.independentPeers).not.toHaveBeenCalled();
  expect(windowShare.independentWindows).not.toHaveBeenCalled();
});

it('disambiguates names and sends to the selected device only', async () => {
  const other = { ...peerMac, name: pc.name };
  vi.mocked(windowShare.independentPeers).mockResolvedValue([pc.id, other.id]);
  render(<Workspace devices={[mac, pc, other]}/>);
  await click('Separate windows');
  const items = within(await screen.findByRole('menu')).getAllByRole('menuitem');
  expect(items[0].textContent).not.toBe(items[1].textContent);
  fireEvent.click(items[1]);
  await screen.findByRole('button', { name: 'Send Notes 1' });
  expect(windowShare.independentStart).toHaveBeenCalledExactlyOnceWith(other.id);
  await click('Send Notes 1');
  expect(windowShare.independentSend).toHaveBeenCalledExactlyOnceWith(other.id, choices[0]);
});

it.each(['accessibility', 'screen_recording'] as const)('offers %s locally without enumerating or opening a display', async kind => {
  vi.spyOn(api, 'requestPermission').mockResolvedValue(null);
  vi.spyOn(api, 'permissions').mockResolvedValue([]);
  render(<Workspace permissions={[{ kind, state: 'NotGranted', required: true }]}/>);
  await click('Separate windows');
  await click('Grant permission');
  expect(api.requestPermission).toHaveBeenCalledExactlyOnceWith(kind);
  expect(windowShare.independentStart).not.toHaveBeenCalled();
  expect(windowShare.independentWindows).not.toHaveBeenCalled();
});

it('sends only the local id and process, never a title or frame supplied by the interface', async () => {
  vi.mocked(windowShare.independentSend).mockRestore();
  const call = vi.spyOn(transport, 'call').mockResolvedValue(null);
  await windowShare.independentSend(pc.id, choices[0]);
  expect(call).toHaveBeenCalledExactlyOnceWith({ method: 'independent_send', params: { peer: pc.id, id: 1, pid: 101 } });
});

it('opens once in strict mode, lists without sending and can cancel a pending display', async () => {
  let finish!: (value: WindowSession) => void;
  vi.mocked(windowShare.independentStart).mockImplementation(() => new Promise(resolve => { finish = resolve; }));
  render(<StrictMode><Workspace/></StrictMode>);
  await click('Separate windows');
  const send = await screen.findByRole('button', { name: 'Send Notes 1' });
  expect(send.hasAttribute('disabled')).toBe(true);
  expect(windowShare.independentWindows).toHaveBeenCalledTimes(1);
  expect(windowShare.independentStart).toHaveBeenCalledExactlyOnceWith(pc.id);
  expect(windowShare.independentSend).not.toHaveBeenCalled();
  await click('Cancel');
  await act(async () => finish(host));
  expect(windowShare.stop).toHaveBeenCalledExactlyOnceWith(host.id);
  expect(screen.queryByRole('dialog')).toBeNull();
});

it('does not restart a stopped or interrupted host even if the peer stays online', async () => {
  render(<Workspace/>);
  await click('Separate windows');
  await screen.findByRole('button', { name: 'Send Notes 1' });
  act(() => publish({ ...host, state: 'closed' }));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(windowShare.independentStart).toHaveBeenCalledTimes(1);
  expect(windowShare.independentSend).not.toHaveBeenCalled();
});

it('retries failed preparation only on request, then allows the empty host to be stopped', async () => {
  vi.mocked(windowShare.independentStart).mockRejectedValueOnce(new Error());
  render(<Workspace/>);
  await click('Separate windows');
  expect((await screen.findByRole('button', { name: 'Send Notes 1' })).hasAttribute('disabled')).toBe(true);
  await screen.findByRole('alert');
  await click('Retry');
  await click('Stop sharing windows');
  expect(windowShare.independentStart).toHaveBeenCalledTimes(2);
  expect(windowShare.stop).toHaveBeenCalledExactlyOnceWith(host.id);
  expect(windowShare.independentSend).not.toHaveBeenCalled();
});

it('starts after a grant only while this picker is still open', async () => {
  const denied = [{ kind: 'screen_recording', state: 'NotGranted', required: true }] as PermissionItem[];
  const view = render(<Workspace permissions={denied}/>);
  await click('Separate windows');
  await click('Cancel');
  view.rerender(<Workspace/>);
  expect(windowShare.independentStart).not.toHaveBeenCalled();
  view.rerender(<Workspace permissions={denied}/>);
  await click('Separate windows');
  await screen.findByRole('button', { name: 'Grant permission' });
  view.rerender(<Workspace/>);
  await screen.findByRole('button', { name: 'Send Notes 1' });
  expect(windowShare.independentStart).toHaveBeenCalledExactlyOnceWith(pc.id);
});

it('batches visible app icons by process, maps replies by identity and falls back on failure', async () => {
  const callbacks = new Map<Element, IntersectionObserverCallback>();
  vi.stubGlobal('IntersectionObserver', class {
    cb: IntersectionObserverCallback;
    constructor(cb: IntersectionObserverCallback) { this.cb = cb; }
    observe(el: Element) { callbacks.set(el, this.cb); }
    disconnect() {}
  });
  const rows = [...choices, { ...choices[0], id: 6, title: 'More Notes' }];
  vi.mocked(windowShare.independentWindows).mockResolvedValue(rows);
  vi.mocked(windowShare.independentWindowIcons).mockResolvedValue([
    { id: 2, pid: 102, png_base64: 'UE5H' },
    { id: 1, pid: 999, png_base64: 'U1RBTEU=' },
  ]);
  try {
    const { container } = render(<Workspace/>);
    await click('Separate windows');
    await screen.findByRole('button', { name: 'Send Notes 1' });
    const icons = [...document.querySelectorAll('.iw-icon')];
    expect(icons.length).toBe(6);
    expect(windowShare.independentWindowIcons).not.toHaveBeenCalled();
    const show = (index: number) => callbacks.get(icons[index])!(
      [{ target: icons[index], isIntersecting: true } as IntersectionObserverEntry], {} as IntersectionObserver);
    await act(async () => { show(0); show(1); show(5); });
    expect(windowShare.independentWindowIcons).toHaveBeenCalledExactlyOnceWith(rows.slice(0, 2));
    expect(icons[0].querySelector('img')).toBeNull();
    const image = icons[1].querySelector('img')!;
    expect(image.getAttribute('src')).toBe('data:image/png;base64,UE5H');
    fireEvent.error(image);
    expect(icons[1].querySelector('svg')).toBeTruthy();
    vi.mocked(windowShare.independentWindowIcons).mockRejectedValue(new Error());
    await act(async () => show(2));
    expect(icons[2].querySelector('svg')).toBeTruthy();
    expect(container.querySelector('[role="alert"]')).toBeNull();
    await click('Send Notes 3');
    expect(windowShare.independentSend).toHaveBeenCalledOnce();
  } finally {
    vi.unstubAllGlobals();
  }
});

it('uses the local shell to load only icon IDs in batches of at most eight', async () => {
  vi.mocked(windowShare.independentWindowIcons).mockRestore();
  const shell = vi.spyOn(transport, 'shell').mockResolvedValue([]);
  const many = Array.from({ length: 19 }, (_, index) => ({ ...choices[0], id: index + 1, pid: index + 100 }));
  vi.mocked(windowShare.independentWindows).mockResolvedValue(many);
  render(<Workspace/>);
  await click('Separate windows');
  await waitFor(() => expect(shell).toHaveBeenCalledTimes(3));
  expect(shell).toHaveBeenNthCalledWith(1, 'independent_window_icons', {
    windows: many.slice(0, 8).map(({ id, pid }) => ({ id, pid })),
  });
  expect(shell).toHaveBeenNthCalledWith(3, 'independent_window_icons', {
    windows: many.slice(16).map(({ id, pid }) => ({ id, pid })),
  });
});
