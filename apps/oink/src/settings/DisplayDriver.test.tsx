// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeAll, beforeEach, expect, it, vi } from 'vitest';
import { OinkProvider, toast } from 'oink-ui';
import { api } from '../api/client';
import { agent } from '../api/store';
import { transport } from '../api/transport';
import type { DisplayDriverStatus } from '../api/types';
import { setLanguage, tr } from '../i18n';
import { SettingsPage } from './SettingsPage';
import { DEFAULT_PREFS, type PrefsApi } from './prefs';
import { settingsIndex } from './schema';

vi.mock('../sponsor/remoteList', () => ({ sponsorList: vi.fn(async () => null) }));

beforeAll(() => {
  Object.defineProperty(window, 'matchMedia', { value: () => ({ matches: true, addEventListener() {}, removeEventListener() {} }) });
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  HTMLElement.prototype.scrollTo = () => {};
  HTMLElement.prototype.scrollIntoView = () => {};
});
beforeEach(() => {
  setLanguage('en');
  vi.spyOn(api, 'cacheUsage').mockResolvedValue([]);
});
afterEach(() => {
  cleanup();
  toast.dismiss();
  agent.reset();
  vi.restoreAllMocks();
});

const status = (state: DisplayDriverStatus['state'], confirmed = false) => ({ state, confirmed });
const prefs = { prefs: DEFAULT_PREFS, set() {}, canEdit: () => true } as unknown as PrefsApi;

function page(platform: 'mac' | 'win' = 'win', open = true) {
  return <OinkProvider defaultMotion="reduced">
    <SettingsPage open={open} platform={platform} api={prefs} capsIme={false} query={tr('提供扩展屏')}
      jump={null} onActive={() => {}} version="test" upgrade={{ available: false, next: '' }}
      perms={{ accessibility: 'granted', network: 'not_required', files: 'granted', audio: 'granted', screen: 'granted' }}
      onGrant={() => {}} onLog={() => {}} onAbout={() => {}} onBlocklist={() => {}}/>
  </OinkProvider>;
}

const button = (name: string) => screen.findByRole('button', { name });
async function openDialog(name: string) {
  fireEvent.click(await button(name));
  return within(await screen.findByRole('dialog'));
}

it('omits the row from both settings panes for unavailable builds and hardware', async () => {
  const read = vi.spyOn(api, 'displayDriverStatus').mockRejectedValueOnce(new Error('unknown method'))
    .mockResolvedValueOnce(status('unsupported')).mockResolvedValueOnce(status('not_installed'));
  const listed = () => settingsIndex('win', 'Virtual display', agent.get()).entries.find(section => section.id === 'layout')!.count;
  const view = render(page('mac'));
  view.rerender(page('win', false));
  expect(read).not.toHaveBeenCalled();
  await act(async () => { view.rerender(page()); });
  expect(read).toHaveBeenCalledTimes(1);
  expect(listed()).toBe(0);
  expect(view.container.querySelector('[data-item="displayDriver"]')).toBeNull();
  view.rerender(page('win', false));
  await act(async () => { view.rerender(page()); });
  expect(agent.get().displayDriver?.state).toBe('unsupported');
  expect(listed()).toBe(0);
  view.rerender(page('win', false));
  view.rerender(page());
  expect(await button('Install')).toBeTruthy();
  expect(listed()).toBe(1);
  expect(view.container.querySelector('[data-section="layout"] [data-group="displays"] [data-item="displayDriver"]')).not.toBeNull();
  view.rerender(page('mac'));
  expect(view.container.querySelector('[data-item="displayDriver"]')).toBeNull();
});

it.each(['zh-Hans', 'en'] as const)('requires confirmation before installing and uninstalling in %s', async language => {
  setLanguage(language);
  vi.spyOn(api, 'displayDriverStatus').mockResolvedValue(status('not_installed'));
  const install = vi.spyOn(api, 'installDisplayDriver').mockResolvedValue(status('installed'));
  const uninstall = vi.spyOn(api, 'uninstallDisplayDriver').mockResolvedValue(status('not_installed'));
  render(page());
  let dialog = await openDialog(tr('安装'));
  expect(install).not.toHaveBeenCalled();
  expect(dialog.getByText(language === 'en' ? /approve the change/ : /管理员批准/).textContent)
    .toMatch(language === 'en' ? /offline.*without connecting.*publisher/ : /无需联网.*不会连接.*发布者/);
  fireEvent.click(dialog.getByRole('button', { name: tr('取消') }));
  expect(install).not.toHaveBeenCalled();
  dialog = await openDialog(tr('安装'));
  fireEvent.click(dialog.getByRole('button', { name: tr('安装') }));
  expect(await button(tr('卸载'))).toBeTruthy();
  expect(install).toHaveBeenCalledOnce();
  expect(uninstall).not.toHaveBeenCalled();
  dialog = await openDialog(tr('卸载'));
  expect(uninstall).not.toHaveBeenCalled();
  fireEvent.click(dialog.getByRole('button', { name: tr('卸载') }));
  expect(await button(tr('安装'))).toBeTruthy();
  expect(uninstall).toHaveBeenCalledOnce();
});

it.each([['version_mismatch', 'Update driver'], ['not_loaded', 'Repair driver']] as const)(
  'allows correction or removal of a managed driver in state %s', async (state, label) => {
    vi.spyOn(api, 'displayDriverStatus').mockResolvedValue(status(state));
    let finish!: (value: DisplayDriverStatus) => void;
    const install = vi.spyOn(api, 'installDisplayDriver').mockReturnValue(new Promise(resolve => { finish = resolve; }));
    render(page());
    expect(await button('Uninstall')).toBeTruthy();
    const dialog = await openDialog(label);
    const confirm = dialog.getByRole('button', { name: label });
    fireEvent.click(confirm);
    fireEvent.click(confirm);
    expect(install).toHaveBeenCalledOnce();
    expect(confirm.hasAttribute('disabled')).toBe(true);
    expect(dialog.getByRole('button', { name: 'Cancel' }).hasAttribute('disabled')).toBe(true);
    expect(dialog.getByRole('status').textContent).toMatch(/Windows/);
    await act(async () => { finish(status('installed', true)); });
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(screen.queryByRole('button', { name: label })).toBeNull();
    expect(await button('Uninstall')).toBeTruthy();
    expect(agent.get().displayDriver?.confirmed).toBe(true);
  },
);

it.each(['unmanaged', 'cancelled', 'error'] as const)('offers a fresh check without changing the driver for %s', async state => {
  const read = vi.spyOn(api, 'displayDriverStatus').mockResolvedValueOnce(status(state)).mockResolvedValue(status('not_installed'));
  const install = vi.spyOn(api, 'installDisplayDriver');
  const uninstall = vi.spyOn(api, 'uninstallDisplayDriver');
  render(page());
  const check = await button('Check again');
  expect(screen.queryByRole('button', { name: /^(Install|Uninstall)$/ })).toBeNull();
  if (state === 'unmanaged') expect(screen.getByText(/Another app installed/)).toBeTruthy();
  fireEvent.click(check);
  expect(await button('Install')).toBeTruthy();
  expect(read).toHaveBeenCalledTimes(2);
  expect(install).not.toHaveBeenCalled();
  expect(uninstall).not.toHaveBeenCalled();
});

it('retains an installed driver when Windows cancels removal, and allows a retry', async () => {
  const read = vi.spyOn(api, 'displayDriverStatus').mockResolvedValue(status('installed'));
  const uninstall = vi.spyOn(api, 'uninstallDisplayDriver').mockResolvedValueOnce(status('cancelled'))
    .mockResolvedValueOnce(status('not_installed'));
  const info = vi.spyOn(toast, 'info');
  render(page());
  let dialog = await openDialog('Uninstall');
  fireEvent.click(dialog.getByRole('button', { name: 'Uninstall' }));
  await waitFor(() => expect(read).toHaveBeenCalledTimes(2));
  expect(info).toHaveBeenCalledWith({ title: 'Cancelled' });
  expect(agent.get().displayDriver?.state).toBe('installed');
  dialog = await openDialog('Uninstall');
  fireEvent.click(dialog.getByRole('button', { name: 'Uninstall' }));
  expect(await button('Install')).toBeTruthy();
  expect(uninstall).toHaveBeenCalledTimes(2);
});

it('unlocks after an IPC failure and confirms again before retrying', async () => {
  vi.spyOn(api, 'displayDriverStatus').mockResolvedValue(status('not_installed'));
  const install = vi.spyOn(api, 'installDisplayDriver').mockRejectedValueOnce(new Error('failed')).mockResolvedValue(status('installed'));
  const errors = vi.spyOn(toast, 'danger');
  render(page());
  let dialog = await openDialog('Install');
  fireEvent.click(dialog.getByRole('button', { name: 'Install' }));
  await waitFor(() => expect(errors).toHaveBeenCalledOnce());
  dialog = await openDialog('Install');
  expect(install).toHaveBeenCalledOnce();
  fireEvent.click(dialog.getByRole('button', { name: 'Install' }));
  expect(await button('Uninstall')).toBeTruthy();
  expect(install).toHaveBeenCalledTimes(2);
});

it('sends fixed driver commands without user arguments over the existing agent connection', async () => {
  const invoke = vi.spyOn(transport, 'call').mockResolvedValue(status('not_installed'));
  await api.displayDriverStatus();
  await api.installDisplayDriver();
  await api.confirmDisplayDriver();
  await api.uninstallDisplayDriver();
  expect(invoke.mock.calls).toEqual([
    [{ method: 'display_driver_status' }],
    [{ method: 'install_display_driver' }],
    [{ method: 'confirm_display_driver' }],
    [{ method: 'uninstall_display_driver' }],
  ]);
});

it('allows a fresh inspection after a failed install and never silently retries installation', async () => {
  vi.spyOn(api, 'displayDriverStatus').mockResolvedValue(status('not_installed'));
  const install = vi.spyOn(api, 'installDisplayDriver').mockResolvedValue(status('error'));
  render(page());
  const dialog = await openDialog('Install');
  fireEvent.click(dialog.getByRole('button', { name: 'Install' }));
  fireEvent.click(await button('Check again'));
  expect(await button('Install')).toBeTruthy();
  expect(install).toHaveBeenCalledOnce();
});

it.each(['en', 'zh-Hans'] as const)('explains all four recovery steps before the local check in %s', async language => {
  setLanguage(language);
  vi.spyOn(api, 'displayDriverStatus').mockResolvedValue(status('installed'));
  let finish!: (value: DisplayDriverStatus) => void;
  const confirm = vi.spyOn(api, 'confirmDisplayDriver').mockReturnValue(new Promise(resolve => { finish = resolve; }));
  const success = vi.spyOn(toast, 'success');
  render(page());
  const dialog = await openDialog(tr('检查屏幕'));
  const text = screen.getByRole('dialog').textContent!;
  expect(text).toMatch(language === 'en' ? /Save your work.*black.*Keep/ : /保存工作.*黑屏.*保留/);
  expect(text).toMatch(language === 'en' ? /graphics or chipset driver update/ : /显卡或芯片组驱动/);
  const steps = dialog.getAllByRole('listitem').map(item => item.textContent);
  expect(steps).toHaveLength(4);
  expect(steps[0]).toMatch(language === 'en' ? /15 seconds.*Keep/ : /15 秒.*保留/);
  expect(steps[1]).toMatch(language === 'en' ? /quit Meldow.*10 seconds/ : /退出 Meldow.*10 秒/);
  expect(steps[2]).toMatch(language === 'en' ? /power button.*restart/ : /电源键.*重启/);
  expect(steps[3]).toMatch(language === 'en' ? /Safe Mode.*Display adapters.*Virtual Display Driver/
    : /安全模式.*显示适配器.*Virtual Display Driver/);
  expect(confirm).not.toHaveBeenCalled();
  const start = dialog.getByRole('button', { name: tr('开始检查') });
  fireEvent.click(start);
  fireEvent.click(start);
  expect(confirm).toHaveBeenCalledOnce();
  expect(start.hasAttribute('disabled')).toBe(true);
  expect(dialog.getByRole('button', { name: tr('取消') }).hasAttribute('disabled')).toBe(true);
  expect(dialog.queryByRole('button', { name: /^(Keep|保留)$/ })).toBeNull();
  expect(dialog.getByRole('status').textContent).toMatch(language === 'en' ? /main screen/ : /主屏/);
  expect(agent.get().displayDriver?.confirmed).toBe(false);
  expect(success).not.toHaveBeenCalled();
  await act(async () => { finish(status('installed', true)); });
  expect(success).toHaveBeenCalledOnce();
  expect(agent.get().displayDriver?.confirmed).toBe(true);
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(screen.queryByRole('button', { name: tr('检查屏幕') })).toBeNull();
  expect(await button(tr('卸载'))).toBeTruthy();
});

it('allows cancellation before a check without connecting a display or granting consent', async () => {
  vi.spyOn(api, 'displayDriverStatus').mockResolvedValue(status('installed'));
  const confirm = vi.spyOn(api, 'confirmDisplayDriver');
  render(page());
  const dialog = await openDialog('Check screens');
  fireEvent.click(dialog.getByRole('button', { name: 'Cancel' }));
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(confirm).not.toHaveBeenCalled();
  expect(agent.get().displayDriver?.confirmed).toBe(false);
  expect((await button('Check screens')).hasAttribute('disabled')).toBe(false);
});

it.each(['cancelled', 'error', 'installed', 'ipc_failure'] as const)(
  'a check that ends in %s without native confirmation never starts sharing', async outcome => {
    vi.spyOn(api, 'displayDriverStatus').mockResolvedValue(status('installed'));
    const confirm = vi.spyOn(api, 'confirmDisplayDriver');
    if (outcome === 'ipc_failure') confirm.mockRejectedValueOnce(new Error('connection closed'));
    else confirm.mockResolvedValueOnce(status(outcome));
    const success = vi.spyOn(toast, 'success');
    const feedback = vi.spyOn(toast, outcome === 'cancelled' || outcome === 'installed' ? 'info' : 'danger');
    render(page());
    const dialog = await openDialog('Check screens');
    fireEvent.click(dialog.getByRole('button', { name: 'Start check' }));
    await waitFor(() => expect(feedback).toHaveBeenCalledOnce());
    expect(success).not.toHaveBeenCalled();
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(agent.get().displayDriver).toEqual(status('installed'));
    await openDialog('Check screens');
    expect(confirm).toHaveBeenCalledOnce();
  },
);

it('offers no check until a managed driver is installed and no repeat after confirmation', async () => {
  vi.spyOn(api, 'displayDriverStatus').mockResolvedValue(status('installed', true));
  const confirm = vi.spyOn(api, 'confirmDisplayDriver');
  render(page());
  expect(await button('Uninstall')).toBeTruthy();
  for (const state of ['installed', 'not_installed', 'unmanaged', 'version_mismatch', 'not_loaded', 'error', 'unsupported'] as const) {
    act(() => agent.adopt('displayDriver', status(state, state === 'installed')));
    expect(screen.queryByRole('button', { name: 'Check screens' })).toBeNull();
  }
  expect(confirm).not.toHaveBeenCalled();
});
