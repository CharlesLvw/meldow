import { expect, it } from 'vitest';
import { shareErrorText } from './errors';
import { sharingIssue } from './extendScreen';
import type { WindowSession } from './types';

const peer = 'b'.repeat(64), other = 'c'.repeat(64);
const session = (direction: WindowSession['direction'], display: boolean, owner = peer) =>
  ({ direction, display, peer: owner }) as WindowSession;
const givesDesktop = session('source', true), showsDesktop = session('viewer', true);
const givesWindow = session('source', false), showsWindow = session('viewer', false);

type Reason = string | undefined;
const free = undefined, desktop = 'independent_gives_screen', windows = 'independent_gives_windows',
  elsewhere = 'independent_other_peer', busy = 'display_request_busy';

// What is shared already, then what stands in the way of single windows, of giving the desktop and of showing one.
it.each<[string, WindowSession[], Reason, Reason, Reason]>([
  ['nothing', [], free, free, free],
  ['the desktop given', [givesDesktop], desktop, busy, busy],
  ['the other desktop shown', [showsDesktop], free, busy, busy],
  ['windows given', [givesWindow], free, windows, free],
  ['windows shown', [showsWindow], free, free, windows],
  ['windows given and shown', [givesWindow, showsWindow], free, windows, windows],
  ['the desktop given and windows shown', [givesDesktop, showsWindow], desktop, busy, busy],
  ['the other desktop shown and windows given', [showsDesktop, givesWindow], free, busy, busy],
  ['a window of a third computer', [session('viewer', false, other)], elsewhere, elsewhere, elsewhere],
  ['the desktop of a third computer', [session('viewer', true, other)], elsewhere, busy, busy],
])('lets each computer give its desktop or single windows beside %s', (_, shared, ...reasons) => {
  (['windows', 'give', 'show'] as const).forEach((use, index) => {
    const reason = reasons[index];
    expect(sharingIssue(shared, peer, use), use).toBe(reason && shareErrorText(reason));
  });
});
