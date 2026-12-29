import { useState } from 'react';
import { DisplayDriverDialog, type DriverChange } from '../settings/DisplayDriver';
import { DisplayCheckDialog } from './DisplayCheckDialog';

export interface DisplayDriverPrompt {
  operation: DriverChange | 'check';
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
    return <DisplayCheckDialog container={container} peerName={peerName} onClose={onClose}/>;
  }
  return <DisplayDriverDialog operation={operation} container={container} onClose={result => {
    if (result?.state !== 'installed') onClose(false);
    else if (result.confirmed) onClose(true);
    else setChecking(true);
  }}/>;
}
