import type { FileProviderStatus } from '../api/types';

/** Only advertise controls once this build has reported a file service. */
export function hasFileProvider(status: FileProviderStatus | null) {
  return !!status?.state && status.state !== 'checking' && status.state !== 'unsupported';
}
