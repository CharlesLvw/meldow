// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeAll, beforeEach, expect, it, vi } from 'vitest';
import { OinkProvider, toast } from 'oink-ui';
import { api } from '../api/client';
import { agent } from '../api/store';
import type { DisplayDriverStatus } from '../api/types';
import type { Device } from '../devices/types';
import { setLanguage, tr } from '../i18n';
import { DEFAULT_ACCENT } from '../settings/appearance';
import { DisplayAction } from '../workspace/Workspace';
import { labels } from '../workspace/labels';
import { DisplaySourceSetup } from './DisplaySourceSetup';
import { windowShare } from './api';
import type { WindowSession } from './types';
import { useDisplayWorkspace } from './useDisplayWorkspace';

const source = { id: 'a'.repeat(64), name: 'Desk', group: 'self', os: 'win' } as Device;
const peer = { id: 'b'.repeat(64), name: 'Studio', group: 'online', os: 'mac' } as Device;
const available = { state: 'available' } as const;
const hidden = { state: 'not_offered' } as const;
const driver = (state: DisplayDriverStatus['state'], confirmed = false): DisplayDriverStatus => ({ state, confirmed });
const rect = { x: 1920, y: 0, width: 1920, height: 1080 };
const session: WindowSession = {
  id: '1'.repeat(32), peer: peer.id, display: true, direction: 'source', state: 'connecting',
  source_window: { id: 1, pid: 0, title: 'Desktop', app_name: 'Desktop', rect },
  geometry: { rect, revision: 1, width: rect.width, height: rect.height }, error: null, offer_sdp: null,
};

function Connected({ device = peer }: { device?: Device }) {
  const devices = [source, device];
  const display = useDisplayWorkspace(true, 'win', devices);
  return <OinkProvider defaultMotion="reduced" defaultAccent={DEFAULT_ACCENT.value}>
    <DisplayAction display={display} devices={devices}/>
    {display.driverPrompt && <DisplaySourceSetup {...display.driverPrompt} container={null}/>}
  </OinkProvider>;
}

beforeAll(() => {
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  Object.defineProperty(window, 'matchMedia', { value: () => ({ matches: true, addEventListener() {}, removeEventListener() {} }) });
});
beforeEach(() => {
  setLanguage('en');
  vi.spyOn(api, 'displayDriverStatus').mockResolvedValue(driver('not_installed'));
  vi.spyOn(api, 'installDisplayDriver').mockResolvedValue(driver('installed'));
  vi.spyOn(api, 'confirmDisplayDriver').mockResolvedValue(driver('installed', true));
  vi.spyOn(windowShare, 'directions').mockResolvedValue([{ peer: peer.id, give: available, show: hidden }]);
  vi.spyOn(windowShare, 'independentPeers').mockResolvedValue([]);
  vi.spyOn(windowShare, 'sessions').mockResolvedValue([]);
  vi.spyOn(windowShare, 'access').mockResolvedValue([]);
  vi.spyOn(windowShare, 'start').mockResolvedValue(session);
  vi.spyOn(windowShare, 'request').mockResolvedValue({ ...session, direction: 'viewer' });
});
afterEach(() => {
  cleanup();
  toast.dismiss();
  agent.reset();
  vi.restoreAllMocks();
  setLanguage('en');
});

async function extend(language: 'en' | 'zh-Hans' = 'en') {
  const button = await screen.findByRole('button', { name: labels[language].extend });
  await waitFor(() => expect(button.getAttribute('aria-description')).toContain(peer.name));
  fireEvent.click(button);
}
const dialog = async () => within(await screen.findByRole('dialog'));

it.each(['en', 'zh-Hans'] as const)('continues to the intended peer only after installation and native confirmation in %s', async language => {
  setLanguage(language);
  let finish!: (status: DisplayDriverStatus) => void;
  vi.mocked(api.confirmDisplayDriver).mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
  render(<Connected/>);
  expect(api.displayDriverStatus).not.toHaveBeenCalled();
  await extend(language);
  const install = await dialog();
  expect(document.documentElement.style.getPropertyValue('--ok-accent').toLowerCase()).toBe(DEFAULT_ACCENT.color);
  expect(api.installDisplayDriver).not.toHaveBeenCalled();
  fireEvent.click(install.getByRole('button', { name: tr('安装') }));
  const check = within(await screen.findByRole('dialog', { name: tr('检查扩展屏兼容性') }));
  expect(document.documentElement.style.getPropertyValue('--ok-accent').toLowerCase()).toBe(DEFAULT_ACCENT.color);
  expect(api.installDisplayDriver).toHaveBeenCalledOnce();
  expect(check.getByText(tr('点击“保留”后，本机桌面将扩展到「{0}」。', peer.name))).toBeTruthy();
  expect(check.getAllByRole('listitem')).toHaveLength(4);
  fireEvent.click(check.getByText(tr('在 Windows 上使用扩展屏')));
  expect(check.getByText(language === 'en' ? /lock screen/ : /锁屏/)).toBeTruthy();
  expect(check.getByText(language === 'en' ? /black bars/ : /黑边/)).toBeTruthy();
  expect(api.confirmDisplayDriver).not.toHaveBeenCalled();
  fireEvent.click(check.getByRole('button', { name: tr('开始检查') }));
  expect(api.confirmDisplayDriver).toHaveBeenCalledOnce();
  expect(windowShare.start).not.toHaveBeenCalled();
  await act(async () => { finish(driver('installed', true)); });
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(windowShare.start).toHaveBeenCalledExactlyOnceWith(peer.id);
  expect(windowShare.request).not.toHaveBeenCalled();
});

it.each([
  ['not_installed', 'Install'], ['version_mismatch', 'Update driver'], ['not_loaded', 'Repair driver'],
] as const)('offers a local correction for %s and stops when cancelled', async (state, action) => {
  vi.mocked(api.displayDriverStatus).mockResolvedValue(driver(state));
  render(<Connected/>);
  await extend();
  const prompt = await dialog();
  expect(prompt.getByRole('button', { name: action })).toBeTruthy();
  fireEvent.click(prompt.getByRole('button', { name: 'Cancel' }));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(api.installDisplayDriver).not.toHaveBeenCalled();
  expect(api.confirmDisplayDriver).not.toHaveBeenCalled();
  expect(windowShare.start).not.toHaveBeenCalled();
});

it.each(['cancelled', 'error'] as const)('never opens a display if driver installation returns %s', async state => {
  vi.mocked(api.installDisplayDriver).mockResolvedValueOnce(driver(state));
  render(<Connected/>);
  await extend();
  fireEvent.click((await dialog()).getByRole('button', { name: 'Install' }));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(api.confirmDisplayDriver).not.toHaveBeenCalled();
  expect(windowShare.start).not.toHaveBeenCalled();
});

it.each(['cancelled', 'error', 'installed'] as const)('requires an explicit Keep after a check returns %s', async state => {
  vi.mocked(api.displayDriverStatus).mockResolvedValue(driver('installed'));
  vi.mocked(api.confirmDisplayDriver).mockResolvedValueOnce(driver(state));
  render(<Connected device={{ ...peer, os: 'win' }}/>);
  await extend();
  fireEvent.click((await dialog()).getByRole('button', { name: 'Start check' }));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(windowShare.start).not.toHaveBeenCalled();
  await extend();
  fireEvent.click((await dialog()).getByRole('button', { name: 'Start check' }));
  await waitFor(() => expect(windowShare.start).toHaveBeenCalledExactlyOnceWith(peer.id));
  expect(api.installDisplayDriver).not.toHaveBeenCalled();
});

it('discards a late native confirmation after a disconnect, even if the same device comes back', async () => {
  let finish!: (status: DisplayDriverStatus) => void;
  vi.mocked(api.displayDriverStatus).mockResolvedValue(driver('installed'));
  vi.mocked(api.confirmDisplayDriver).mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
  const view = render(<Connected/>);
  await extend();
  fireEvent.click((await dialog()).getByRole('button', { name: 'Start check' }));
  view.rerender(<Connected device={{ ...peer, group: 'offline' }}/>);
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  view.rerender(<Connected/>);
  await act(async () => { finish(driver('installed', true)); });
  expect(windowShare.start).not.toHaveBeenCalled();
  expect(windowShare.request).not.toHaveBeenCalled();
});

it('does not inspect or change the viewer’s driver when the user chooses the remote desktop', async () => {
  vi.mocked(windowShare.directions).mockResolvedValue([{ peer: peer.id, give: available, show: available }]);
  render(<Connected device={{ ...peer, os: 'win' }}/>);
  const menu = () => screen.getByRole('button', { name: labels.en.extend });
  await waitFor(() => expect(menu().getAttribute('aria-haspopup')).toBeTruthy());
  fireEvent.click(menu());
  fireEvent.click(await screen.findByRole('menuitem', { name: tr('在本机显示「{0}」的扩展桌面', peer.name) }));
  await waitFor(() => expect(windowShare.request).toHaveBeenCalledExactlyOnceWith(peer.id));
  expect(api.displayDriverStatus).not.toHaveBeenCalled();
  expect(api.installDisplayDriver).not.toHaveBeenCalled();
  expect(api.confirmDisplayDriver).not.toHaveBeenCalled();
  expect(windowShare.start).not.toHaveBeenCalled();
});

it.each([
  ['unmanaged', /Another app installed/], ['unsupported', /only supports viewing/], ['error', /Check your Meldow installation/],
] as const)('explains %s without offering any installer', async (state, description) => {
  vi.mocked(api.displayDriverStatus).mockResolvedValue(driver(state));
  const warning = vi.spyOn(toast, 'warning');
  render(<Connected/>);
  await extend();
  await waitFor(() => expect(warning).toHaveBeenCalledWith(expect.objectContaining({ description: expect.stringMatching(description) })));
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(api.installDisplayDriver).not.toHaveBeenCalled();
  expect(api.confirmDisplayDriver).not.toHaveBeenCalled();
  expect(windowShare.start).not.toHaveBeenCalled();
});
