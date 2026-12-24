import React from 'react';
import { act, fireEvent, render } from '@testing-library/react-native';
import { AgentIntakePanel } from '../AgentIntakePanel';

const listeners: Record<string, (e?: any) => void> = {};
const mockStart = jest.fn();
const mockStop = jest.fn();
let mockSaved: string | null = null;

jest.mock('expo-speech-recognition', () => ({
  ExpoSpeechRecognitionModule: {
    isRecognitionAvailable: () => true,
    requestPermissionsAsync: async () => ({ granted: true }),
    start: (o: unknown) => mockStart(o),
    stop: () => mockStop(),
    addListener: (event: string, listener: (e?: any) => void) => {
      listeners[event] = listener;
      return { remove: () => {} };
    },
  },
}));
jest.mock('expo-secure-store', () => ({
  getItemAsync: jest.fn(async () => mockSaved),
  setItemAsync: jest.fn(async (_key: string, value: string) => { mockSaved = value; }),
}));
jest.mock('../../../services/api/photoRead', () => ({ readShipmentMessage: jest.fn(), readShipmentPhoto: jest.fn() }));
jest.mock('../photoPick', () => ({ choosePhoto: jest.fn() }));

jest.setTimeout(30_000);

const flush = () => act(async () => { for (let i = 0; i < 5; i++) await Promise.resolve(); });
const lang = () => mockStart.mock.calls.at(-1)![0].lang;

async function openMic() {
  const view = render(
    <AgentIntakePanel start={{ mode: 'voice' }} note="" hasActiveJob={false} navigation={{ navigate: jest.fn() }} onClose={jest.fn()} />,
  );
  await flush();
  act(() => listeners.start());
  return view;
}

beforeEach(() => { mockStart.mockClear(); mockStop.mockClear(); });

it('listens for Philippine English, with place names as hints', async () => {
  await openMic();
  expect(lang()).toBe('en-PH');
  expect(mockStart.mock.calls[0][0].contextualStrings).toEqual(expect.arrayContaining(['Las Piñas City', 'Muntinlupa City', 'BF Martinville']));
});

it('switches to Filipino mid-sentence without losing words, and remembers it', async () => {
  const view = await openMic();
  act(() => listeners.result({ results: [{ transcript: 'send a box' }], isFinal: false }));
  fireEvent.press(view.getByText('Filipino'));
  expect(mockStop).toHaveBeenCalledTimes(1);
  act(() => listeners.end());
  expect(lang()).toBe('fil-PH');
  view.getByText('send a box');
  view.unmount();

  mockStart.mockClear();
  await openMic();
  expect(lang()).toBe('fil-PH');
});

it('falls back to US English once where the phone lacks the language', async () => {
  const view = await openMic();
  act(() => listeners.error({ error: 'language-not-supported' }));
  act(() => listeners.end());
  expect(lang()).toBe('en-US');
  expect(view.queryByText(/not available in this language/)).toBeNull();

  const starts = mockStart.mock.calls.length;
  act(() => listeners.error({ error: 'language-not-supported' }));
  act(() => listeners.end());
  expect(mockStart).toHaveBeenCalledTimes(starts);
  view.getByText(/not available in this language/);
});
