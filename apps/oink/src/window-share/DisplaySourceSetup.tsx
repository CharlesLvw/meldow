import { useState } from 'react';
import { tr } from '../i18n';
import { DisplayDriverDialog, type DriverChange } from '../settings/DisplayDriver';
import { DisplayCheckDialog } from './DisplayCheckDialog';

export interface DisplayDriverPrompt {
  operation: DriverChange | 'check';
  /** Where the desktop goes. Without it the driver is for single windows. */
  peerName?: string;
  onClose: (confirmed: boolean) => void;
}

/** This sequence only follows an explicit request to extend this desktop or to
 * share its windows. Installing the driver alone does not authorize the first display. */
export function DisplaySourceSetup({ operation, peerName, container, onClose }: DisplayDriverPrompt & {
  container: HTMLElement | null;
}) {
  const [checking, setChecking] = useState(false);
  if (operation === 'check' || checking) {
    return <DisplayCheckDialog container={container} onClose={onClose} next={peerName
      ? tr('点击“保留”后，本机桌面将扩展到「{0}」。', peerName)
      : tr('独立窗口也要用虚拟显示器。点击“保留”后，就可以选择要发送的窗口。')}/>;
  }
  return <DisplayDriverDialog operation={operation} container={container} onClose={result => {
    if (result?.state !== 'installed') onClose(false);
    else if (result.confirmed) onClose(true);
    else setChecking(true);
  }}/>;
}
