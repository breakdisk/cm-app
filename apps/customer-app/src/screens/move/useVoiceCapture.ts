/**
 * One go at the mic, as a hook: what has been heard so far (kept across the
 * recogniser's own pauses), whether it is listening, the seconds left, and
 * the error to show. The same rules as the Voice screen — see voice.ts.
 */
import { useCallback, useEffect, useRef, useState } from 'react';
import {
  addVoiceListener, EMPTY_TRANSCRIPT, foldResult, isPause, requestVoicePermission, settle, shouldResume,
  startListening, stopListening, VOICE_MAX_MS, voiceErrorMessage, type Transcript,
} from './voice';
import { chooseVoiceLanguage, fallBackLanguage, loadVoiceLanguage, type VoiceLanguage } from './voiceLanguage';

export function useVoiceCapture(enabled: boolean) {
  const [said, setSaid] = useState<Transcript>(EMPTY_TRANSCRIPT);
  const [listening, setListening] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [secondsLeft, setSecondsLeft] = useState(VOICE_MAX_MS / 1000);
  const [language, setLanguage] = useState<VoiceLanguage>('en-PH');
  const startedAt = useRef(0);
  const userStopped = useRef(false);
  const failed = useRef(false);

  const begin = useCallback(() => {
    startedAt.current = Date.now();
    userStopped.current = false;
    failed.current = false;
    setError(null);
    setSecondsLeft(VOICE_MAX_MS / 1000);
    startListening();
  }, []);

  const stop = useCallback(() => {
    userStopped.current = true;
    stopListening();
  }, []);

  /** Listen for another language. A session under way ends, and its 'end' starts the next one in it. */
  const switchLanguage = useCallback((next: VoiceLanguage) => {
    chooseVoiceLanguage(next);
    setLanguage(next);
    stopListening();
  }, []);

  /** Forget what was heard, once it has been sent. */
  const reset = useCallback(() => {
    setSaid(EMPTY_TRANSCRIPT);
    setListening(false);
    setError(null);
  }, []);

  useEffect(() => {
    if (!enabled) return;
    const subs = [
      addVoiceListener('start', () => { setListening(true); setError(null); }),
      addVoiceListener('end', () => {
        setSaid(settle);
        if (shouldResume({ userStopped: userStopped.current, failed: failed.current, elapsedMs: Date.now() - startedAt.current })) {
          startListening();
          return;
        }
        setListening(false);
      }),
      addVoiceListener('result', (e) => setSaid((prev) => foldResult(prev, e?.results?.[0]?.transcript, !!e?.isFinal))),
      addVoiceListener('error', (e) => {
        if (isPause(e?.error) && !userStopped.current) return;
        if (fallBackLanguage(e?.error)) return;
        failed.current = true;
        const message = voiceErrorMessage(e?.error, e?.message);
        if (message) setError(message);
        setListening(false);
      }),
    ];
    let cancelled = false;
    Promise.all([requestVoicePermission(), loadVoiceLanguage()]).then(([granted, saved]) => {
      if (cancelled) return;
      setLanguage(saved);
      if (granted) begin();
      else setError(voiceErrorMessage('not-allowed'));
    });
    return () => {
      cancelled = true;
      subs.forEach((sub) => sub?.remove());
      userStopped.current = true;
      stopListening();
    };
  }, [enabled, begin]);

  // The minute: counted down, and the recording stops at zero.
  useEffect(() => {
    if (!listening) return;
    const t = setInterval(() => {
      const left = Math.max(0, Math.ceil((VOICE_MAX_MS - (Date.now() - startedAt.current)) / 1000));
      setSecondsLeft(left);
      if (left === 0) { userStopped.current = true; stopListening(); }
    }, 500);
    return () => clearInterval(t);
  }, [listening]);

  return { said, listening, error, secondsLeft, language, switchLanguage, begin, stop, reset };
}
