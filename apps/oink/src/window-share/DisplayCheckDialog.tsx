import { useRef, useState } from 'react';
import { Button, Dialog, toast, type DialogProps } from 'oink-ui';
import { ApiFailure, api } from '../api/client';
import { driverBusyText } from './errors';
import { agent } from '../api/store';
import { tr } from '../i18n';
import './display-check.css';

/** The real monitor's native prompt owns both the Keep button and the
 * timeout. Opening this explanation alone must never change any display. */
export function DisplayCheckDialog({ container, next, onClose }: {
  container: HTMLElement | null;
  /** What follows once the person has chosen Keep. */
  next?: string;
  onClose: (confirmed: boolean) => void;
}) {
  const [busy, setBusy] = useState(false);
  const pending = useRef(false);
  const start = async () => {
    if (pending.current) return;
    pending.current = true;
    setBusy(true);
    let confirmed = false;
    try {
      const result = await api.confirmDisplayDriver();
      confirmed = result.state === 'installed' && result.confirmed;
      if (result.state === 'cancelled') {
        toast.info({ title: tr('未保留这次屏幕设置，可重新检查。') });
      } else if (result.state === 'error') {
        toast.danger({ title: tr('屏幕检查未通过，请检查原有屏幕是否正常后再重试。') });
      } else {
        agent.adopt('displayDriver', result);
        if (!confirmed) toast.info({ title: tr('未能确认屏幕状态，请检查虚拟显示器驱动后重试。') });
      }
    } catch (error) {
      const busy = driverBusyText(error instanceof ApiFailure ? error.detail : undefined);
      toast.danger({ title: busy ?? tr('未能确认屏幕状态，请检查虚拟显示器驱动后重试。') });
    }
    onClose(confirmed);
  };

  return <Dialog {...({ contained: true } as Partial<DialogProps>)} open container={container}
    size={520} align="start" dismissible={!busy} onOpenChange={open => { if (!open && !pending.current) onClose(false); }}
    title={tr('检查扩展屏兼容性')}
    description={tr('请先保存工作。检查会临时连接一块虚拟显示器，少数电脑可能黑屏。只有原有屏幕都显示正常时，才在主屏上点击“保留”。')}
    actions={<>
      <Button disabled={busy} onClick={() => onClose(false)}>{tr('取消')}</Button>
      <Button variant="accent" disabled={busy} loading={busy} onClick={() => void start()}>{tr('开始检查')}</Button>
    </>}>
    <section className="display-check">
      {next && <p>{next}</p>}
      {busy && <p role="status">{tr('请在这台电脑的主屏上确认。看不见提示时，请等待自动恢复。')}</p>}
      <h3>{tr('如果原有屏幕变黑')}</h3>
      <ol>
        <li>{tr('先等 15 秒。没有点击“保留”，Meldow 会自动撤销这次检查。')}</li>
        <li>{tr('如果已连接另一台电脑，请在那台电脑上停止扩展屏或退出 Meldow。虚拟显示器将在 10 秒内断开。')}</li>
        <li>{tr('如果仍然黑屏，请长按电源键关机，再开机。Windows 重启后会自动移除临时显示器。')}</li>
        <li>{tr('如果重启后仍然黑屏，请进入 Windows 安全模式，在“设备管理器 › 显示适配器”中卸载 Virtual Display Driver，然后重启。')}</li>
      </ol>
      <p>{tr('升级显卡或芯片组驱动的主版本前，请先卸载虚拟显示器驱动。')}</p>
      <details>
        <summary>{tr('在 Windows 上使用扩展屏')}</summary>
        <p>{tr('首次使用需安装驱动。每次连接虚拟显示器可能需要几秒。锁屏和管理员确认界面不会显示在另一台电脑上。')}</p>
        <p>{tr('分辨率由驱动提供，窗口比例不同时画面会留黑边。可在 Windows 显示设置中调整文字和应用的缩放比例。')}</p>
      </details>
    </section>
  </Dialog>;
}
