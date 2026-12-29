// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeAll, beforeEach, expect, it, vi } from 'vitest';
import { StrictMode } from 'react';
import { OinkProvider, toast } from 'oink-ui';
import { api } from '../api/client';
import { agent } from '../api/store';
import { transport } from '../api/transport';
import type { DisplayDriverStatus, PermissionItem } from '../api/types';
import type { Device } from '../devices/types';
import { setLanguage, tr } from '../i18n';
import { DisplayAction } from '../workspace/Workspace';
import { labels } from '../workspace/labels';
import { DisplaySourceSetup } from './DisplaySourceSetup';
import { windowShare } from './api';
import type { DisplayDirections } from './extendScreen';
import { IndependentAction, IndependentDialog } from './IndependentWindows';
import type { SharedWindow, WindowSession } from './types';
import { useDisplayWorkspace } from './useDisplayWorkspace';

const mac = { id: 'a'.repeat(64), group: 'self', os: 'mac', name: 'Local' } as Device;
const pc = { id: 'b'.repeat(64), group: 'online', os: 'win', name: 'Studio' } as Device;
const peerMac = { ...mac, id: 'd'.repeat(64), group: 'online' as const, name: 'Laptop' };
const fromPc = [{ ...pc, group: 'self' }, peerMac] as Device[];
const available = { state: 'available' } as const;
const hidden = { state: 'not_offered' } as const;
const driver = (state: DisplayDriverStatus['state'], confirmed = false): DisplayDriverStatus => ({ state, confirmed });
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
    <DisplayAction display={display} devices={devices}/>
    {control.selected && <IndependentDialog control={control} peer={control.selected}
      devices={devices} permissions={permissions} container={null}/>}
    {display.driverPrompt && <DisplaySourceSetup {...display.driverPrompt} container={null}/>}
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
  vi.spyOn(windowShare, 'independentStopEmpty').mockImplementation(async id => {
    publish({ ...host, id, state: 'closed' });
    return true;
  });
  vi.spyOn(windowShare, 'independentWindows').mockResolvedValue(choices);
  vi.spyOn(windowShare, 'independentWindowIcons').mockResolvedValue([]);
  vi.spyOn(windowShare, 'independentWindowMenus').mockResolvedValue(true);
  vi.spyOn(api, 'displayDriverStatus').mockResolvedValue(driver('installed', true));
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

/** A Windows computer that can give its windows to the Mac beside it. */
const pcCanGive = () => {
  vi.mocked(windowShare.independentPeers).mockResolvedValue([peerMac.id]);
  vi.mocked(windowShare.directions).mockResolvedValue([{ peer: peerMac.id, give: available, show: available }]);
};

it.each([
  { language: 'en', source: 'mac', target: pc }, { language: 'zh-Hans', source: 'mac', target: pc },
  { language: 'en', source: 'mac', target: peerMac }, { language: 'zh-Hans', source: 'mac', target: peerMac },
  { language: 'en', source: 'win', target: peerMac }, { language: 'zh-Hans', source: 'win', target: peerMac },
] as const)('opens directly and sends five windows from $source to $target.os before returning each one in $language', async ({ language, source, target }) => {
  setLanguage(language);
  if (source === 'win') pcCanGive();
  else vi.mocked(windowShare.independentPeers).mockResolvedValue([target.id]);
  render(<Workspace platform={source} devices={source === 'win' ? fromPc : [mac, target]} testBuild/>);
  await click(tr('独立窗口'));
  await screen.findByRole('button', { name: tr('发送「{0}」', choices[0].title) });
  expect(screen.queryByText(/Windows 11 24H2/)).toBeNull();
  expect(windowShare.independentSend).not.toHaveBeenCalled();
  expect(windowShare.independentStart).not.toHaveBeenCalled();
  expect(windowShare.start).not.toHaveBeenCalled();
  for (const win of choices.slice(0, 4)) {
    await click(tr('发送「{0}」', win.title));
    await waitFor(() => expect(windowShare.independentSend).toHaveBeenLastCalledWith(target.id, win));
  }
  expect(windowShare.independentStart).toHaveBeenCalledExactlyOnceWith(target.id);
  await click(tr('发送「{0}」', 'Notes 5'));
  expect(windowShare.independentSend).toHaveBeenCalledTimes(5);
  expect(await screen.findByRole('button', { name: tr('将「{0}」送回本机', 'Notes 5') })).toBeTruthy();
  expect(screen.getByRole('button', { name: tr('管理独立窗口'), hidden: true }).textContent).not.toContain('/4');
  await click(tr('将「{0}」送回本机', 'Notes 2'));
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
  expect(windowShare.independentStart).toHaveBeenCalledTimes(1);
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

it.each([
  ['mac', [mac, peerMac]], ['win', fromPc],
] as const)('explains an incompatible Mac in a test build on %s without opening windows, and refreshes after reconnect', async (platform, members) => {
  const devices = [...members];
  const hint = vi.spyOn(toast, 'info');
  pcCanGive();
  vi.mocked(windowShare.independentPeers).mockResolvedValue([]);
  const view = render(<Workspace platform={platform} devices={devices}/>);
  await screen.findByRole('button', { name: 'Extend display' });
  expect(screen.queryByRole('button', { name: 'Separate windows' })).toBeNull();
  view.rerender(<Workspace platform={platform} devices={devices} testBuild/>);
  await click('Separate windows');
  expect(hint).toHaveBeenCalledWith(expect.objectContaining({ title: expect.stringContaining('connected directly') }));
  expect(windowShare.independentStart).not.toHaveBeenCalled();
  expect(windowShare.independentWindows).not.toHaveBeenCalled();
  vi.mocked(windowShare.independentPeers).mockResolvedValue([peerMac.id]);
  await act(async () => { window.dispatchEvent(new Event('focus')); });
  await click('Separate windows');
  await screen.findByRole('button', { name: 'Send Notes 1' });
  expect(windowShare.independentStart).not.toHaveBeenCalled();
  await click('Send Notes 1');
  await waitFor(() => expect(windowShare.independentStart).toHaveBeenCalledExactlyOnceWith(peerMac.id));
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
  expect(windowShare.independentStart).not.toHaveBeenCalled();
  await click('Send Notes 1');
  await waitFor(() => expect(windowShare.independentStart).toHaveBeenCalledExactlyOnceWith(peerMac.id));
});

it.each(['en', 'zh-Hans'] as const)('asks a Windows source for its driver before the picker opens in %s', async language => {
  setLanguage(language);
  pcCanGive();
  vi.mocked(api.displayDriverStatus).mockResolvedValue(driver('not_installed'));
  vi.spyOn(api, 'installDisplayDriver').mockResolvedValue(driver('installed'));
  vi.spyOn(api, 'confirmDisplayDriver').mockResolvedValue(driver('installed', true));
  render(<Workspace platform="win" devices={fromPc}/>);
  await click(tr('独立窗口'));
  await click(tr('安装'));
  await screen.findByRole('dialog', { name: tr('检查扩展屏兼容性') });
  // The desktop goes nowhere, so neither the dialog nor the other button may say so.
  expect(screen.queryByText(tr('点击“保留”后，本机桌面将扩展到「{0}」。', peerMac.name))).toBeNull();
  expect(screen.queryByText(labels[language].waiting)).toBeNull();
  expect(screen.getByRole('button', { name: tr('独立窗口'), hidden: true }).hasAttribute('disabled')).toBe(true);
  expect(windowShare.independentWindows).not.toHaveBeenCalled();
  await click(tr('开始检查'));
  await screen.findByRole('button', { name: tr('发送「{0}」', 'Notes 1') });
  expect(screen.getAllByRole('dialog')).toHaveLength(1);
  expect(windowShare.independentStart).not.toHaveBeenCalled();
  expect(windowShare.start).not.toHaveBeenCalled();
});

it.each([
  ['unmanaged', 'Another app installed this driver'], ['unsupported', 'only supports viewing'],
] as const)('explains why a Windows source with the driver %s cannot give windows', async (state, reason) => {
  const warning = vi.spyOn(toast, 'warning');
  pcCanGive();
  vi.mocked(api.displayDriverStatus).mockResolvedValue(driver(state));
  render(<Workspace platform="win" devices={fromPc}/>);
  await click('Separate windows');
  await waitFor(() => expect(warning).toHaveBeenCalledExactlyOnceWith({
    title: 'Could not start sharing windows', description: expect.stringContaining(reason),
  }));
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(windowShare.independentWindows).not.toHaveBeenCalled();
});

it.each(['cancel', 'offline'] as const)('opens no picker if the driver check of a Windows source ends with %s', async reason => {
  pcCanGive();
  vi.mocked(api.displayDriverStatus).mockResolvedValue(driver('installed'));
  let kept!: (status: DisplayDriverStatus) => void;
  vi.spyOn(api, 'confirmDisplayDriver').mockReturnValue(new Promise(resolve => { kept = resolve; }));
  const view = render(<Workspace platform="win" devices={fromPc}/>);
  await click('Separate windows');
  if (reason === 'cancel') await click('Cancel');
  else {
    await click('Start check');
    view.rerender(<Workspace platform="win" devices={[fromPc[0], { ...peerMac, group: 'offline' }]}/>);
    view.rerender(<Workspace platform="win" devices={fromPc}/>);
    await act(async () => kept(driver('installed', true)));
  }
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(await screen.findByRole('button', { name: 'Separate windows' })).toBeTruthy();
  expect(windowShare.independentWindows).not.toHaveBeenCalled();
});

it('offers no windows on hardware that can give no picture', async () => {
  pcCanGive();
  vi.mocked(windowShare.directions).mockResolvedValue([{ peer: peerMac.id, give: hidden, show: available }]);
  render(<Workspace platform="win" devices={fromPc} testBuild/>);
  await screen.findByRole('button', { name: 'Show desktop' });
  expect(screen.queryByRole('button', { name: 'Separate windows' })).toBeNull();
});

it('asks who can take the windows of a Windows source again once its hardware has been checked', async () => {
  let checked!: (rows: DisplayDirections[]) => void;
  vi.mocked(windowShare.directions).mockResolvedValueOnce([])
    .mockReturnValueOnce(new Promise(resolve => { checked = resolve; }));
  vi.mocked(windowShare.independentPeers).mockResolvedValueOnce([]).mockResolvedValue([peerMac.id]);
  render(<Workspace platform="win" devices={fromPc} testBuild/>);
  await waitFor(() => expect(windowShare.directions).toHaveBeenCalledTimes(2));
  expect(windowShare.independentPeers).toHaveBeenCalledOnce();
  expect(screen.queryByRole('button', { name: 'Separate windows' })).toBeNull();
  await act(async () => checked([{ peer: peerMac.id, give: available, show: hidden }]));
  await click('Separate windows');
  expect(await screen.findByRole('button', { name: 'Send Notes 1' })).toBeTruthy();
});

it.each([
  ['en', 'On this version of Windows, menus and pop-ups are missing from the picture. Windows 11 24H2 and later include them.'],
  ['zh-Hans', '这个 Windows 版本投过去的画面里没有下拉菜单和弹出窗口，Windows 11 24H2 起才有。'],
] as const)('says in the picker that menus stay behind on older versions of Windows in %s', async (language, text) => {
  setLanguage(language);
  pcCanGive();
  vi.mocked(windowShare.independentWindowMenus).mockResolvedValue(false);
  render(<Workspace platform="win" devices={fromPc}/>);
  await click(tr('独立窗口'));
  expect(await screen.findByText(text)).toBeTruthy();
});

it.each((['mac', 'win'] as const).flatMap(platform => [
  { platform, shown: 'the desktop', display: true }, { platform, shown: 'a window', display: false },
]))('sends windows from $platform while it shows $shown of the other computer', async ({ platform, display }) => {
  const target = platform === 'win' ? peerMac : pc;
  if (platform === 'win') pcCanGive();
  render(<Workspace platform={platform} devices={platform === 'win' ? fromPc : [mac, pc]}/>);
  act(() => publish({ ...item(choices[4]), direction: 'viewer', display, peer: target.id }));
  await click('Separate windows');
  await click('Send Notes 1');
  await screen.findByRole('button', { name: 'Return Notes 1 to this computer' });
  expect(windowShare.independentStart).toHaveBeenCalledExactlyOnceWith(target.id);
  expect(windowShare.independentSend).toHaveBeenCalledExactlyOnceWith(target.id, choices[0]);
});

it('keeps the test action out of an unpaired workspace', async () => {
  render(<Workspace devices={[mac]} testBuild/>);
  await act(async () => {});
  expect(screen.queryByRole('button', { name: 'Separate windows' })).toBeNull();
  expect(windowShare.independentPeers).not.toHaveBeenCalled();
});

it.each([
  ['mac', [mac, pc]], ['win', fromPc],
] as const)('says why %s gives no windows beside its own desktop', async (platform, members) => {
  const hint = vi.spyOn(toast, 'info');
  if (platform === 'win') pcCanGive();
  render(<Workspace platform={platform} devices={[...members]}/>);
  act(() => publish({ ...host, display: true, peer: members[1].id }));
  await click('Separate windows');
  expect(hint).toHaveBeenLastCalledWith({ id: 'independent-unavailable',
    title: 'This computer’s desktop is already extended. Drag the window onto the extended display.' });
  expect(screen.getByRole('button', { name: /Stop extending/ })).toBeTruthy();
  expect(windowShare.independentWindows).not.toHaveBeenCalled();
});

it('says why the desktop cannot be extended beside single windows, until they are back', async () => {
  const hint = vi.spyOn(toast, 'info');
  render(<Workspace/>);
  act(() => publish(host));
  const button = await screen.findByRole('button', { name: 'Extend display' });
  await waitFor(() => expect(button.getAttribute('aria-description')).toContain('Return the separate windows'));
  expect(button.hasAttribute('data-unavailable')).toBe(true);
  fireEvent.click(button);
  expect(hint).toHaveBeenCalledExactlyOnceWith({ id: 'extend-unavailable',
    title: 'Return the separate windows before extending the desktop.' });
  expect(windowShare.start).not.toHaveBeenCalled();
  act(() => publish({ ...host, state: 'closed' }));
  await click('Extend display');
  expect(windowShare.start).toHaveBeenCalledExactlyOnceWith(pc.id);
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
  expect(windowShare.independentStart).not.toHaveBeenCalled();
  await click('Send Notes 1');
  expect(windowShare.independentStart).toHaveBeenCalledExactlyOnceWith(other.id);
  await waitFor(() => expect(windowShare.independentSend).toHaveBeenCalledExactlyOnceWith(other.id, choices[0]));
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

it('keeps browsing, focusing and closing the picker free of display creation', async () => {
  render(<StrictMode><Workspace/></StrictMode>);
  await click('Separate windows');
  const send = await screen.findByRole('button', { name: 'Send Notes 1' });
  expect(send.hasAttribute('disabled')).toBe(false);
  expect(windowShare.independentWindows).toHaveBeenCalledTimes(1);
  await act(async () => { window.dispatchEvent(new Event('focus')); window.dispatchEvent(new Event('focus')); });
  expect(windowShare.independentWindows).toHaveBeenCalledTimes(1);
  await click('Refresh');
  expect(windowShare.independentWindows).toHaveBeenCalledTimes(2);
  await click('Cancel');
  expect(windowShare.independentStart).not.toHaveBeenCalled();
  expect(windowShare.independentSend).not.toHaveBeenCalled();
  expect(windowShare.stop).not.toHaveBeenCalled();
  expect(windowShare.independentStopEmpty).not.toHaveBeenCalled();
});

it.each(['cancel', 'unmount'] as const)('retires a late empty display on %s and never sends after cancellation', async mode => {
  let finish!: (value: WindowSession) => void;
  vi.mocked(windowShare.independentStart).mockImplementation(() => new Promise(resolve => { finish = resolve; }));
  const view = render(<Workspace/>);
  await click('Separate windows');
  await click('Send Notes 1');
  expect(windowShare.independentStart).toHaveBeenCalledExactlyOnceWith(pc.id);
  expect(windowShare.independentSend).not.toHaveBeenCalled();
  if (mode === 'unmount') view.unmount();
  else await click('Cancel');
  await act(async () => finish(host));
  expect(windowShare.independentStopEmpty).toHaveBeenCalledExactlyOnceWith(host.id);
  expect(windowShare.stop).not.toHaveBeenCalled();
  expect(windowShare.independentSend).not.toHaveBeenCalled();
  expect(screen.queryByRole('dialog')).toBeNull();
});

it('starts only once when two windows are clicked before the display is ready', async () => {
  let finish!: (value: WindowSession) => void;
  vi.mocked(windowShare.independentStart).mockImplementation(() => new Promise(resolve => { finish = resolve; }));
  render(<Workspace/>);
  await click('Separate windows');
  await click('Send Notes 1');
  await click('Send Notes 2');
  expect(windowShare.independentStart).toHaveBeenCalledExactlyOnceWith(pc.id);
  expect(windowShare.independentSend).not.toHaveBeenCalled();
  await act(async () => { publish(host); finish(host); });
  expect(windowShare.independentSend).toHaveBeenCalledExactlyOnceWith(pc.id, choices[0]);
  expect(windowShare.independentStopEmpty).not.toHaveBeenCalled();
});

it('says where to find the other way and stops an empty host without sending a window', async () => {
  vi.mocked(windowShare.sessions).mockResolvedValue([host]);
  render(<Workspace/>);
  await click('Manage windows');
  await screen.findByText(/drag it across as set in Settings › Input/);
  await click('Stop sharing windows');
  expect(windowShare.stop).toHaveBeenCalledExactlyOnceWith(host.id);
  expect(windowShare.independentSend).not.toHaveBeenCalled();
  expect(screen.queryByRole('dialog')).toBeNull();
});

it('does not restart an interrupted host even if the peer stays online', async () => {
  vi.mocked(windowShare.sessions).mockResolvedValue([host]);
  render(<Workspace/>);
  await click('Manage windows');
  await screen.findByRole('button', { name: 'Stop sharing windows' });
  act(() => publish({ ...host, state: 'closed' }));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(windowShare.independentStart).not.toHaveBeenCalled();
  expect(windowShare.independentSend).not.toHaveBeenCalled();
});

it('retries a failed start only when the user selects a window again', async () => {
  vi.mocked(windowShare.independentStart).mockRejectedValueOnce(new Error());
  render(<Workspace/>);
  await click('Separate windows');
  await click('Send Notes 1');
  await screen.findByRole('alert');
  expect(windowShare.independentStopEmpty).not.toHaveBeenCalled();
  expect(windowShare.independentSend).not.toHaveBeenCalled();
  await click('Send Notes 3');
  await waitFor(() => expect(windowShare.independentSend).toHaveBeenCalledExactlyOnceWith(pc.id, choices[2]));
  expect(windowShare.independentStart).toHaveBeenCalledTimes(2);
});

it('removes a new empty host after the first send fails and leaves another choice available', async () => {
  vi.mocked(windowShare.independentSend).mockRejectedValueOnce(new Error());
  render(<Workspace/>);
  await click('Separate windows');
  await click('Send Notes 2');
  await screen.findByRole('alert');
  expect(windowShare.independentStopEmpty).toHaveBeenCalledExactlyOnceWith(host.id);
  expect(windowShare.stop).not.toHaveBeenCalled();
  const retry = { ...host, id: 'c'.repeat(32) };
  vi.mocked(windowShare.independentStart).mockImplementationOnce(async () => {
    publish(retry);
    return retry;
  });
  await click('Send Notes 3');
  await screen.findByRole('button', { name: 'Return Notes 3 to this computer' });
  expect(windowShare.independentStart).toHaveBeenCalledTimes(2);
});

it('never stops a pre-existing host or a simultaneous drop on a failed send', async () => {
  vi.mocked(windowShare.independentSend).mockImplementationOnce(async () => { publish(item(choices[1])); throw new Error(); });
  vi.mocked(windowShare.independentStopEmpty).mockResolvedValueOnce(false);
  render(<Workspace/>);
  await click('Separate windows');
  await click('Send Notes 1');
  await screen.findByRole('alert');
  expect(windowShare.independentStopEmpty).toHaveBeenCalledExactlyOnceWith(host.id);
  vi.mocked(windowShare.independentSend).mockRejectedValueOnce(new Error());
  await click('Send Notes 3');
  await screen.findByRole('alert');
  expect(windowShare.independentStart).toHaveBeenCalledTimes(1);
  expect(windowShare.independentStopEmpty).toHaveBeenCalledTimes(1);
  expect(windowShare.stop).not.toHaveBeenCalled();
  expect(screen.getByRole('button', { name: 'Return Notes 2 to this computer' })).toBeTruthy();
});

it('lists after a grant but still waits for an explicit selection', async () => {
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
  expect(windowShare.independentStart).not.toHaveBeenCalled();
  await click('Send Notes 1');
  expect(windowShare.independentStart).toHaveBeenCalledExactlyOnceWith(pc.id);
});

it('passes only the exact session ID when requesting cleanup of a new empty display', async () => {
  vi.mocked(windowShare.independentStopEmpty).mockRestore();
  const call = vi.spyOn(transport, 'call').mockResolvedValue(true);
  await expect(windowShare.independentStopEmpty(host.id)).resolves.toBe(true);
  expect(call).toHaveBeenCalledExactlyOnceWith({ method: 'independent_stop_empty', params: { session_id: host.id } });
});

it('asks the local shell whether the picture includes menus', async () => {
  vi.mocked(windowShare.independentWindowMenus).mockRestore();
  const shell = vi.spyOn(transport, 'shell').mockResolvedValue(false);
  await expect(windowShare.independentWindowMenus()).resolves.toBe(false);
  expect(shell).toHaveBeenCalledExactlyOnceWith('independent_window_menus');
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
    // The rows are in the page before the effects that observe them have run.
    await waitFor(() => expect(icons.every(icon => callbacks.has(icon))).toBe(true));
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
    await waitFor(() => expect(windowShare.independentSend).toHaveBeenCalledOnce());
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
