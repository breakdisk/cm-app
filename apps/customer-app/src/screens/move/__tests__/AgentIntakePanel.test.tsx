import React from 'react';
import { act, fireEvent, render } from '@testing-library/react-native';
import { AgentIntakePanel } from '../AgentIntakePanel';
import { readShipmentMessage, readShipmentPhoto, type PhotoReading } from '../../../services/api/photoRead';

jest.mock('../../../services/api/photoRead', () => ({
  readShipmentMessage: jest.fn(),
  readShipmentPhoto: jest.fn(),
}));
jest.mock('../photoPick', () => ({ choosePhoto: jest.fn() }));

// The first render pays for the Babel transform of the whole screen.
jest.setTimeout(30_000);

const blank = { name: '', phone: '', address: '', city: '', country: '' };
const reading = (over: Partial<PhotoReading> = {}): PhotoReading => ({
  kind: 'parcel', confidence: 0.9, pieces: 1, items: [], description: '', weight_kg: null,
  sender: { ...blank }, receiver: { ...blank }, ...over,
});

const message = readShipmentMessage as jest.Mock;
const photo = readShipmentPhoto as jest.Mock;

function open(start: React.ComponentProps<typeof AgentIntakePanel>['start']) {
  const navigation = { navigate: jest.fn() };
  const onClose = jest.fn();
  const view = render(
    <AgentIntakePanel start={start} note="" hasActiveJob={false} navigation={navigation} onClose={onClose} />,
  );
  return { view, navigation, onClose };
}

const flush = () => act(async () => { await Promise.resolve(); });

async function say(view: ReturnType<typeof render>, text: string) {
  fireEvent.changeText(view.getByLabelText('Your message'), text);
  fireEvent.press(view.getByLabelText('Send'));
  await flush();
}

const PHOTO = { mode: 'photo' as const, photo: { uri: 'file:///label.jpg', base64: 'aGVsbG8=', mediaType: 'image/jpeg' } };

beforeEach(() => { message.mockReset(); photo.mockReset(); });

it('chats from a first answer to a confirmed card', async () => {
  message.mockResolvedValueOnce({ reading: reading({ receiver: { ...blank, city: 'Dubai', country: 'AE' } }), failure: null });
  const { view, navigation } = open({ mode: 'voice' });
  await say(view, 'a parcel going to Dubai');
  view.getByText("I have Dubai as the destination. What is the receiver's name and contact number?");
  view.getByText('a parcel going to Dubai');

  message.mockResolvedValueOnce({
    reading: reading({ receiver: { ...blank, name: 'Sam Example', phone: '+971500000000' } }), failure: null,
  });
  await say(view, 'Sam Example, +971 50 000 0000');
  expect(message.mock.calls[1][1]).toMatchObject({
    asked: ['receiver.name', 'receiver.phone'],
    current: { 'receiver.city': 'Dubai' },
  });
  // Older messages stay, and the profile's name is the sender.
  view.getByText('a parcel going to Dubai');
  view.getByText('Test User');

  fireEvent.press(view.getByText('Yes, this is correct'));
  view.getByText(/^Before I fill the form:/);
  expect(navigation.navigate).not.toHaveBeenCalled();
  fireEvent.press(view.getByText('Finish in the form'));
  expect(navigation.navigate).toHaveBeenCalledWith('Booking', expect.objectContaining({
    prefill: expect.objectContaining({ to_city: 'Dubai', to_name: 'Sam Example', from_name: 'Test User' }),
  }));
});

it('keeps the words when a read fails and sends them again', async () => {
  message.mockResolvedValueOnce({ reading: null, failure: 'the reader took too long to answer' });
  const { view, navigation } = open({ mode: 'voice' });
  await say(view, 'a parcel for Sam');
  view.getByText(/I couldn't read that: the reader took too long to answer/);
  view.getByText('a parcel for Sam');
  expect(navigation.navigate).not.toHaveBeenCalled();

  message.mockResolvedValueOnce({ reading: reading({ receiver: { ...blank, name: 'Sam' } }), failure: null });
  fireEvent.press(view.getByText('Try again'));
  await flush();
  expect(message.mock.calls[1][0]).toBe('a parcel for Sam');
  expect(view.queryByText('Try again')).toBeNull();
});

it('says why a photo failed and stays usable by typing', async () => {
  photo.mockResolvedValueOnce({ reading: null, failure: 'your sign-in has expired — sign in again' });
  const { view } = open(PHOTO);
  await flush();
  view.getByText(/I couldn't read the photo: your sign-in has expired/);
  view.getByText('Try again');

  message.mockResolvedValueOnce({ reading: reading({ receiver: { ...blank, city: 'Cebu' } }), failure: null });
  await say(view, 'to Cebu');
  view.getByText('Yes, this is correct');
  // The photo can still be tried again.
  view.getByText('Try again');
});

it('hands furniture to the planner', async () => {
  message.mockResolvedValueOnce({ reading: reading({ kind: 'load' }), failure: null });
  const { view, navigation, onClose } = open({ mode: 'voice' });
  await say(view, 'move my sofa');
  expect(onClose).toHaveBeenCalledWith(true);
  expect(navigation.navigate).toHaveBeenCalledWith('MoveThinking', { prompt: 'move my sofa', mode: 'voice', hasActiveJob: false });
});

it('opens the card for editing by hand when the reader is down', async () => {
  photo.mockResolvedValueOnce({ reading: null, failure: 'reading is not switched on for this account' });
  const { view } = open(PHOTO);
  await flush();
  fireEvent.press(view.getByText('Fill in by hand'));
  fireEvent.changeText(view.getByLabelText('Receiver city'), 'Cebu');
  fireEvent.press(view.getByLabelText('Done editing'));
  view.getByText('Cebu');
});
