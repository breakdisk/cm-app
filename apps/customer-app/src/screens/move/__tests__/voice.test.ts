import { EMPTY_TRANSCRIPT, foldResult, isPause, mergeTranscript, settle, shouldResume, transcriptText, VOICE_MAX_MS, voiceErrorMessage } from '../voice';

describe('mergeTranscript', () => {
  test('a later result replaces the earlier one', () => {
    expect(mergeTranscript('move my sofa', 'move my sofa and two boxes')).toBe('move my sofa and two boxes');
  });

  test('an empty or missing result keeps what was already heard', () => {
    expect(mergeTranscript('move my sofa', '')).toBe('move my sofa');
    expect(mergeTranscript('move my sofa', '   ')).toBe('move my sofa');
    expect(mergeTranscript('move my sofa', undefined)).toBe('move my sofa');
    expect(mergeTranscript('move my sofa', null)).toBe('move my sofa');
  });

  test('surrounding space is dropped', () => {
    expect(mergeTranscript('', '  two pallets to the warehouse  ')).toBe('two pallets to the warehouse');
  });
});

describe('voiceErrorMessage', () => {
  test('known failures say what to do instead', () => {
    expect(voiceErrorMessage('not-allowed')).toMatch(/Settings/);
    expect(voiceErrorMessage('no-speech')).toMatch(/say it again/);
    expect(voiceErrorMessage('service-not-allowed')).toMatch(/Type it instead/);
  });

  // The customer tapped stop. Telling them it failed would be a lie.
  test('an aborted session says nothing', () => {
    expect(voiceErrorMessage('aborted')).toBe('');
  });

  test('an unknown code falls back to the platform message, then to plain words', () => {
    expect(voiceErrorMessage('something-new', 'Recognizer busy')).toBe('Recognizer busy');
    expect(voiceErrorMessage('something-new', '   ')).toMatch(/Tap the circle/);
    expect(voiceErrorMessage()).toMatch(/Tap the circle/);
  });
});

describe('a long request across pauses', () => {
  test('each finished phrase is kept, so the start is not lost', () => {
    let t = EMPTY_TRANSCRIPT;
    t = foldResult(t, 'send a parcel', false);
    t = foldResult(t, 'send a parcel 1 kg', true);
    t = foldResult(t, 'going to Dubai', false);
    t = foldResult(t, 'going to Dubai from Abu Dhabi', true);
    expect(transcriptText(t)).toBe('send a parcel 1 kg going to Dubai from Abu Dhabi');
  });

  test('a phrase cut off when the recogniser stops is kept too', () => {
    const t = settle(foldResult(foldResult(EMPTY_TRANSCRIPT, 'two boxes', true), 'to Makati', false));
    expect(t).toEqual({ committed: 'two boxes to Makati', interim: '' });
  });

  test('an empty interim result does not wipe the phrase in progress', () => {
    const t = foldResult(foldResult(EMPTY_TRANSCRIPT, 'a sofa', false), '', false);
    expect(transcriptText(t)).toBe('a sofa');
  });

  // Android 13+ segmented sessions differ by phone: some restart the partial
  // with no final, some send cumulative partials, some send a final holding
  // only the last phrase. None of them may cost words already heard.
  test('a partial that starts a new phrase without a final keeps the old one', () => {
    let t = EMPTY_TRANSCRIPT;
    t = foldResult(t, 'from Maria Santos', false);
    t = foldResult(t, 'from Maria Santos 88 Ayala Avenue Makati', false);
    t = foldResult(t, 'to Jose', false);
    t = foldResult(t, 'to Jose Dela Cruz in Cebu', false);
    expect(transcriptText(t)).toBe('from Maria Santos 88 Ayala Avenue Makati to Jose Dela Cruz in Cebu');
  });

  test('a new phrase that starts with the same words still keeps the old one', () => {
    let t = EMPTY_TRANSCRIPT;
    t = foldResult(t, 'going to can you help me on this chat', false);
    t = foldResult(t, 'going to Dubai', false);
    expect(transcriptText(t)).toBe('going to can you help me on this chat going to Dubai');
  });

  test('a final holding only the last words does not replace the whole phrase', () => {
    let t = EMPTY_TRANSCRIPT;
    t = foldResult(t, 'one box 3 kilos going to Dubai', false);
    t = foldResult(t, 'going to Dubai', true);
    expect(transcriptText(t)).toBe('one box 3 kilos going to Dubai');
  });

  test('cumulative results repeat nothing already kept', () => {
    let t = EMPTY_TRANSCRIPT;
    t = foldResult(t, 'one box', true);
    t = foldResult(t, 'one box to Cebu', false);
    expect(transcriptText(t)).toBe('one box to Cebu');
    t = foldResult(t, 'One box to Cebu.', true);
    expect(transcriptText(t)).toBe('One box to Cebu.');
  });

  test('a recogniser revising its words while you speak is not a new phrase', () => {
    let t = EMPTY_TRANSCRIPT;
    t = foldResult(t, 'send to', false);
    t = foldResult(t, 'send two boxes', false);
    t = foldResult(t, 'send two boxes to Makati', false);
    expect(transcriptText(t)).toBe('send two boxes to Makati');
  });

  test('it listens again after a pause, until stopped, failed or out of time', () => {
    expect(shouldResume({ userStopped: false, failed: false, elapsedMs: 5_000 })).toBe(true);
    expect(shouldResume({ userStopped: true, failed: false, elapsedMs: 5_000 })).toBe(false);
    expect(shouldResume({ userStopped: false, failed: true, elapsedMs: 5_000 })).toBe(false);
    expect(shouldResume({ userStopped: false, failed: false, elapsedMs: VOICE_MAX_MS })).toBe(false);
  });
});

describe('isPause', () => {
  it('treats silence before the first word and between phrases as a pause', () => {
    expect(isPause('no-speech')).toBe(true);
    expect(isPause('speech-timeout')).toBe(true);
    expect(isPause('not-allowed')).toBe(false);
    expect(isPause('network')).toBe(false);
    expect(isPause(undefined)).toBe(false);
    expect(voiceErrorMessage('speech-timeout', 'No speech input.')).toBe(voiceErrorMessage('no-speech'));
  });
});
