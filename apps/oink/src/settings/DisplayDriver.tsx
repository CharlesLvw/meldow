import { useRef, useState } from 'react';
import { Button, Dialog, toast, type DialogProps } from 'oink-ui';
import { ApiFailure, api } from '../api/client';
import { driverBusyText } from '../window-share/errors';
import { agent } from '../api/store';
import type { DisplayDriverStatus } from '../api/types';
import { tr } from '../i18n';
import { DisplayCheckDialog } from '../window-share/DisplayCheckDialog';

export type DriverChange = 'install' | 'update' | 'repair';
type Operation = DriverChange | 'uninstall';

export function driverChange(status: DisplayDriverStatus): DriverChange | undefined {
  switch (status.state) {
    case 'not_installed': return 'install';
    case 'version_mismatch': return 'update';
    case 'not_loaded': return 'repair';
  }
}

export function displayDriverDescription(status: DisplayDriverStatus): string {
  switch (status.state) {
    case 'not_installed': return tr('虚拟显示器驱动未安装。安装后可将本机桌面扩展到另一台电脑。');
    case 'installed': return status.confirmed
      ? tr('虚拟显示器驱动已安装。可将本机桌面扩展到另一台电脑。')
      : tr('虚拟显示器驱动已安装。请先检查原有屏幕能否正常显示。');
    case 'unmanaged': return tr('其他应用已安装同款驱动。Meldow 不会改动它。如需切换，请先在原应用中卸载驱动，再重新检测。');
    case 'version_mismatch': return tr('虚拟显示器驱动版本不匹配，请更新驱动。');
    case 'not_loaded': return tr('虚拟显示器驱动未能加载。请修复驱动，或卸载后重新安装。');
    case 'cancelled': return tr('操作已取消。请重新检测虚拟显示器驱动的状态。');
    case 'error': return tr('无法确认虚拟显示器驱动的状态。请检查 Meldow 是否安装完整，再重新检测。');
    case 'unsupported': return '';
  }
}

function operationLabel(operation: Operation) {
  switch (operation) {
    case 'install': return tr('安装');
    case 'update': return tr('更新驱动');
    case 'repair': return tr('修复驱动');
    case 'uninstall': return tr('卸载');
  }
}

function dialogTitle(operation: Operation) {
  switch (operation) {
    case 'install': return tr('安装虚拟显示器驱动？');
    case 'update': return tr('更新虚拟显示器驱动？');
    case 'repair': return tr('修复虚拟显示器驱动？');
    case 'uninstall': return tr('卸载虚拟显示器驱动？');
  }
}

/** Settings and a local request to extend the desktop require the same
 * explicit consent. Only report success after Windows confirms the change. */
export function DisplayDriverDialog({ operation, container, onClose }: {
  operation: Operation;
  container: HTMLElement | null;
  onClose: (result?: DisplayDriverStatus) => void;
}) {
  const [busy, setBusy] = useState(false);
  const pending = useRef(false);
  const run = async () => {
    if (pending.current) return;
    pending.current = true;
    setBusy(true);
    let result: DisplayDriverStatus | undefined;
    try {
      const next = await (operation === 'uninstall' ? api.uninstallDisplayDriver() : api.installDisplayDriver());
      if (next.state === 'cancelled') {
        // Cancellation can also happen on uninstall. Keep the last known
        // status until Windows reports whether the driver is still present.
        toast.info({ title: tr('已取消') });
        await agent.refresh('displayDriver', api.displayDriverStatus).catch(() => {});
      } else {
        agent.adopt('displayDriver', next);
        if (next.state === (operation === 'uninstall' ? 'not_installed' : 'installed')) result = next;
        else toast.danger({ title: tr('虚拟显示器驱动操作未完成'), description: displayDriverDescription(next) });
      }
    } catch (error) {
      const busy = driverBusyText(error instanceof ApiFailure ? error.detail : undefined);
      toast.danger({ title: tr('虚拟显示器驱动操作未完成'), description: busy ?? tr('请检查 Meldow 是否安装完整，再重试。') });
    }
    onClose(result);
  };
  return <Dialog {...({ contained: true } as Partial<DialogProps>)} open size={440} container={container}
    dismissible={!busy} onOpenChange={value => { if (!value && !pending.current) onClose(); }}
    title={dialogTitle(operation)}
    description={operation === 'uninstall'
      ? tr('卸载后，本机仍可显示其他电脑的扩展桌面。要把本机桌面扩展到其他电脑，需重新安装驱动。卸载需要管理员批准。')
      : tr('驱动随 Meldow 安装包提供，无需联网。安装时只将驱动存入 Windows，不会连接新屏幕。继续后需要管理员批准，Windows 还可能请你确认是否信任发布者。')}
    actions={<>
      <Button disabled={busy} onClick={() => onClose()}>{tr('取消')}</Button>
      <Button variant={operation === 'uninstall' ? 'danger' : 'accent'} disabled={busy} loading={busy}
        onClick={() => void run()}>{operationLabel(operation)}</Button>
    </>}>
    {busy && <p role="status">{tr('请完成 Windows 的管理员确认，然后等待操作结束。')}</p>}
  </Dialog>;
}

export function DisplayDriverControl({ status }: { status: DisplayDriverStatus }) {
  const root = useRef<HTMLSpanElement>(null);
  const [operation, setOperation] = useState<Operation | null>(null);
  const [reading, setReading] = useState(false);
  const [checking, setChecking] = useState(false);
  if (status.state === 'unsupported') return null;

  const read = async () => {
    setReading(true);
    try {
      await agent.refresh('displayDriver', api.displayDriverStatus);
    } catch (error) {
      const busy = driverBusyText(error instanceof ApiFailure ? error.detail : undefined);
      toast.danger({ title: tr('虚拟显示器驱动操作未完成'), description: busy ?? tr('请检查 Meldow 是否安装完整，再重试。') });
    } finally { setReading(false); }
  };
  const change = driverChange(status);
  const actions: Operation[] = change ? [change] : [];
  if (['installed', 'version_mismatch', 'not_loaded'].includes(status.state)) actions.push('uninstall');
  const container = root.current?.closest<HTMLElement>('.win') ?? null;
  const busy = reading || checking || !!operation;
  return <span className="setp__btns" ref={root}>
    {status.state === 'installed' && !status.confirmed && <Button size="sm" variant="accent" disabled={busy}
      onClick={() => setChecking(true)}>{tr('检查屏幕')}</Button>}
    {checking && <DisplayCheckDialog container={container} onClose={confirmed => {
      setChecking(false);
      if (confirmed) toast.success({ title: tr('屏幕检查通过，可以开启扩展屏了。') });
    }}/>}
    {actions.map(action => <Button key={action} size="sm" disabled={busy} onClick={() => setOperation(action)}>
      {operationLabel(action)}
    </Button>)}
    {!actions.length && <Button size="sm" disabled={busy} loading={reading} onClick={() => void read()}>
      {tr('重新检测')}
    </Button>}
    {operation && <DisplayDriverDialog operation={operation} container={container} onClose={() => setOperation(null)}/>}
  </span>;
}
