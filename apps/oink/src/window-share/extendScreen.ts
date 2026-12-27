import { tr } from '../i18n';

export type DisplayDirection = 'give' | 'show';
export type DisplayAvailability =
  | { state: 'available' }
  | { state: 'action_required'; reason: 'update_required' | 'direct_required' | 'paused' | 'unavailable' }
  | { state: 'not_offered' };
export interface DisplayDirections {
  peer: string;
  give: DisplayAvailability;
  show: DisplayAvailability;
}

const directions: DisplayDirection[] = ['give', 'show'];

/** A resolvable problem keeps its action. Only the backend can offer a direction. */
export function offeredDirections(row?: DisplayDirections): DisplayDirection[] {
  return row ? directions.filter(direction => row[direction].state !== 'not_offered') : [];
}

export function extendScreenLabel(direction: DisplayDirection, name: string): string {
  return direction === 'give'
    ? tr('把本机桌面扩展到「{0}」', name)
    : tr('在本机显示「{0}」的扩展桌面', name);
}

export function displayIssue(status: DisplayAvailability, name: string): string | undefined {
  if (status.state !== 'action_required') return;
  switch (status.reason) {
    case 'update_required': return tr('请在「{0}」上更新 Meldow，再使用这个方向的扩展屏。', name);
    case 'direct_required': return tr('扩展屏需要直连。请将两台电脑接入同一局域网后重试。');
    case 'paused': return tr('共享已暂停。请在暂停共享的电脑上恢复共享，再开启扩展屏。');
    case 'unavailable': return tr('暂时无法开启扩展屏，请检查两台电脑的连接后重试。');
  }
}
