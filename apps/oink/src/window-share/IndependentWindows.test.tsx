// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeAll, beforeEach, expect, it, vi } from 'vitest';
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

function Workspace({ devices = [mac, pc], platform = 'mac', permissions = [] }: {
  devices?: Device[]; platform?: 'mac' | 'win'; permissions?: PermissionItem[];
}) {
  const display = useDisplayWorkspace(true, platform, devices, permissions);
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
  vi.spyOn(windowShare, 'independentStart').mockImplementation(async () => { publish(host); return host; });
  vi.spyOn(windowShare, 'independentWindows').mockResolvedValue(choices);
  vi.spyOn(windowShare, 'independentSend').mockImplementation(async (_, win) => { publish(item(win)); return null; });
  vi.spyOn(windowShare, 'stop').mockImplementation(async id => {
    const affected = id === host.id ? [...choices.map(item), host] : choices.map(item).filter(s => s.id === id);
    for (const s of affected) publish({ ...s, state: 'closed' });
    return null;
  });
  vi.spyOn(agent, 'refresh').mockResolvedValue(undefined);
});
afterEach(() => { cleanup(); toast.dismiss(); agent.reset(); vi.restoreAllMocks(); setLanguage('en'); });
const click = async (name: string) => fireEvent.click(await screen.findByRole('button', { name }));

it.each(['en', 'zh-Hans'] as const)('sends four selected windows and restores them separately in %s', async language => {
  setLanguage(language);
  render(<Workspace/>);
  await click(tr('独立窗口'));
  expect(windowShare.independentWindows).not.toHaveBeenCalled();
  await click(tr('开启独立窗口'));
  expect(windowShare.independentStart).toHaveBeenCalledExactlyOnceWith(pc.id);
  expect(windowShare.start).not.toHaveBeenCalled();
  for (const win of choices.slice(0, 4)) {
    await click(tr('发送「{0}」', win.title));
    expect(windowShare.independentSend).toHaveBeenLastCalledWith(pc.id, win);
  }
  expect(await screen.findByText(tr('已共享 4 个窗口。请先送回一个窗口。'))).toBeTruthy();
  expect(screen.queryByText(tr('可发送的窗口'))).toBeNull();
  await click(tr('将「{0}」送回 Mac', 'Notes 2'));
  expect(windowShare.stop).toHaveBeenCalledExactlyOnceWith(item(choices[1]).id);
  await click(tr('发送「{0}」', 'Notes 5'));
  await click(tr('完成'));
  expect(windowShare.stop).toHaveBeenCalledTimes(1);
  await click(tr('管理独立窗口'));
  await click(tr('停止并全部送回'));
  expect(windowShare.stop).toHaveBeenLastCalledWith(host.id);
  await click(tr('独立窗口'));
  expect(await screen.findByRole('button', { name: tr('开启独立窗口') })).toBeTruthy();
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
  act(() => publish({ ...host, error: 'independent_limit: four windows' }));
  expect(warning).toHaveBeenCalledWith(expect.objectContaining({ title: 'Could not send window' }));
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
  const other = { ...pc, id: 'c'.repeat(64) };
  vi.mocked(windowShare.independentPeers).mockResolvedValue([pc.id, other.id]);
  render(<Workspace devices={[mac, pc, other]}/>);
  await click('Separate windows');
  const items = within(await screen.findByRole('menu')).getAllByRole('menuitem');
  expect(items[0].textContent).not.toBe(items[1].textContent);
  fireEvent.click(items[1]);
  await click('Start sharing windows');
  expect(windowShare.independentStart).toHaveBeenCalledExactlyOnceWith(other.id);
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
