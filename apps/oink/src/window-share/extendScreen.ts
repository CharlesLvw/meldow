import { tr } from '../i18n';
import { shareErrorText } from './errors';
import type { WindowSession } from './types';

export type DisplayDirection = 'give' | 'show';
/** What a person can ask for: single windows, or an extended display in one direction. */
export type SharingUse = 'windows' | DisplayDirection;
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

/** Why `wanted` cannot begin beside what is shared already. A computer gives
 * either its desktop or single windows, whatever it shows meanwhile. All of it
 * is with one peer, and only one desktop is extended at a time. */
export function sharingIssue(shared: readonly WindowSession[], peer: string, wanted: SharingUse): string | undefined {
  const display = wanted !== 'windows';
  // For "show" it is the other computer that gives.
  const direction = wanted === 'show' ? 'viewer' : 'source';
  if (display && shared.some(s => s.display)) return shareErrorText('display_request_busy');
  if (shared.some(s => s.peer !== peer)) return shareErrorText('independent_other_peer');
  if (shared.some(s => s.direction === direction && s.display !== display)) {
    return shareErrorText(display ? 'independent_gives_windows' : 'independent_gives_screen');
  }
}
