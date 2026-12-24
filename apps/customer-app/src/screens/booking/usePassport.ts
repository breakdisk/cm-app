/** State of the booking's passport step. It outlives the step's own view. */
import { useEffect, useState } from 'react';
import { getStoredToken } from '../../services/api/auth';
import {
  discardPhoto, isHeld, passportNumber, passportOnFile, uploadPassport, type PassportOnFile,
} from '../../services/passport';

export function usePassport(stepOpen: boolean, online: boolean) {
  const [uri, setUri]         = useState<string | null>(null);
  const [number, setNumber]   = useState('');
  const [upload, setUpload]   = useState<'idle' | 'sending' | 'accepted' | 'failed'>('idle');
  const [error, setError]     = useState('');
  const [onFile, setOnFile]   = useState<PassportOnFile | null>(null);
  const [replacing, setReplacing] = useState(false);

  useEffect(() => {
    if (!stepOpen || !online) return;
    let live = true;
    // Unknown (offline, demo, server error) just asks for a photo.
    passportOnFile().then(found => { if (live) setOnFile(found); }).catch(() => {});
    return () => { live = false; };
  }, [stepOpen, online]);

  const held     = !replacing && isHeld(onFile);
  const accepted = upload === 'accepted';
  const done     = accepted || held;
  const filed    = passportNumber(number);
  /** Offline and not yet on the server: goes into the queue with the booking. */
  const queued   = !done && !online && uri && filed ? { uri, number: filed } : undefined;

  function pick(next: string | null) {
    if (uri && uri !== next) discardPhoto(uri);
    setUri(next);
    setUpload('idle');
    setError('');
  }

  function clear() {
    pick(null);
    setNumber('');
  }

  async function send() {
    if (!uri || !filed) return;
    setUpload('sending');
    setError('');
    try {
      if (!(await getStoredToken())) {
        setUpload('failed');
        setError('Sign in with your phone number to send your passport.');
        return;
      }
      await uploadPassport(uri, filed);
      setUpload('accepted');
      setUri(null);
    } catch (e: any) {
      const status = e?.status ?? 0;
      setUpload('failed');
      setError(
        status === 401 ? 'Your session expired. Please sign in again.'
          : status >= 400 && status < 500 ? `Your passport was not accepted: ${e.message}`
            : "Couldn't send your passport. Check your connection and try again.",
      );
    }
  }

  return {
    uri, number, setNumber, upload, error, held, accepted, onFile, queued, pick, send,
    numberInvalid: number.trim() !== '' && !filed,
    ready: done || !!queued,
    /** Photograph another one instead of the one uploaded or on file. */
    replace: () => { setReplacing(true); clear(); },
    /** A new booking starts from what the server holds. */
    reset: () => { setReplacing(false); clear(); setOnFile(null); },
  };
}
