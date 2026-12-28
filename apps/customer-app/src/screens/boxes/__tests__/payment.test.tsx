/** Paying for a box order by card or cash. */
import React from 'react';
import { act, fireEvent, render, waitFor } from '@testing-library/react-native';
import { AppState, RefreshControl } from 'react-native';
import { BoxOrderScreen } from '../BoxOrderScreen';
import { BoxReadyScreen } from '../BoxReadyScreen';
import { BoxOrderDetailScreen } from '../BoxOrderDetailScreen';
import { BoxOrdersScreen } from '../BoxOrdersScreen';
import { BoxPaymentScreen } from '../BoxPaymentScreen';
import { PaymentWebViewScreen } from '../../booking/PaymentWebView';
import {
  createBoxOrder, getBoxOrder, getPackingOffers, listBoxOrders, payWithCash, priceReady, sendReady,
  type BoxOrder, type BoxPayment,
} from '../../../services/api/boxOrders';
import { dayKey } from '../../../utils/localDate';
import { ORDER, PARTNER, refusal } from './fixtures';

const mockNav = { navigate: jest.fn(), replace: jest.fn(), goBack: jest.fn() };
jest.mock('@react-navigation/native', () => ({ useNavigation: () => mockNav }));
jest.mock('../../booking/BookingScreen', () => ({ CountryPickerRN: () => null }));
jest.mock('../../../services/api/boxOrders', () => ({
  ...jest.requireActual('../../../services/api/boxOrders'),
  getPackingOffers: jest.fn(), createBoxOrder: jest.fn(), getBoxOrder: jest.fn(), listBoxOrders: jest.fn(),
  priceReady: jest.fn(), sendReady: jest.fn(), payWithCash: jest.fn(),
}));
jest.mock('expo-location', () => ({}));
jest.mock('../../../lib/currentPlace', () => ({
  ...jest.requireActual('../../../lib/currentPlace'), currentPlace: jest.fn(async () => null),
}));
jest.mock('../../../services/api/tenant', () => ({ getMyTenant: jest.fn(async () => ({ currency: 'AED' })) }));
jest.mock('@react-native-community/netinfo', () => ({ useNetInfo: () => ({ isConnected: true }) }));
jest.mock('expo-image-picker', () => ({}));
jest.mock('../../../services/api/auth', () => ({ getStoredToken: jest.fn(async () => 'jwt') }));
jest.mock('../../../services/passport', () => ({
  ...jest.requireActual('../../../services/passport'), passportOnFile: jest.fn(async () => ({ status: 'approved' })),
}));
jest.mock('../../../services/api/points', () => ({
  ...jest.requireActual('../../../services/api/points'),
  getMyPoints: jest.fn(async () => ({ enabled: false, balance: 0 })),
}));
const mockCheckout = { opened: jest.fn(), ordered: jest.fn() };
jest.mock('../../../services/checkoutSteps', () => ({ startCheckout: jest.fn(() => mockCheckout) }));
jest.mock('../../../services/api/addresses', () => ({ lookupByCity: jest.fn(async () => []) }));
jest.mock('../../../components/AwbQRCode', () => ({ AwbQRCode: () => null }));
jest.mock('../../../components/DeliveryPinCard', () => ({
  DeliveryPinCard: (props: object) => require('react').createElement('PinCard', props),
}));
jest.mock('react-native-webview', () => ({ WebView: 'WebView' }));

jest.setTimeout(30_000);
const WAIT = { timeout: 3_000 };
const offers = getPackingOffers as jest.Mock;
const create = createBoxOrder as jest.Mock;
const read = getBoxOrder as jest.Mock;
const ask = priceReady as jest.Mock;
const send = sendReady as jest.Mock;
const toCash = payWithCash as jest.Mock;
const URL = 'https://pay.example.com/page';

const payment = (changes: Partial<BoxPayment> = {}): BoxPayment => ({
  method: 'card', status: 'waiting', amount_cents: 12_500, checkout_url: URL,
  pay_until: '2026-12-26T10:30:00Z', ...changes,
});
/** The packing order with this payment. */
const packed = (p: BoxPayment | null, changes: Partial<BoxOrder> = {}): BoxOrder =>
  ({ ...ORDER, state: 'packing_ordered', packing: { ...ORDER.packing!, payment: p }, ...changes });

beforeEach(() => {
  jest.clearAllMocks();
  offers.mockReset().mockResolvedValue([{ ...PARTNER, card_available: true }]);
  create.mockReset().mockResolvedValue(packed(payment()));
  read.mockReset().mockResolvedValue(ORDER);
  send.mockReset().mockResolvedValue(undefined);
  toCash.mockReset();
});

const PREFILL = {
  from_name: 'Ana', from_phone: '+971501234567', from_line: '12 Marina Walk', from_city: 'Dubai',
  from_zip: '00000', from_country: 'AE',
};
async function filled() {
  const ui = render(<BoxOrderScreen route={{ params: { prefill: PREFILL } }} />);
  fireEvent.press(await ui.findByRole('button', { name: 'Add one Jumbo box' }, WAIT));
  return ui;
}
const orderPacking = (ui: ReturnType<typeof render>) =>
  fireEvent.press(ui.getByRole('button', { name: 'Order packing' }));

test('cash is chosen first, and only cash is shown where card is not available', async () => {
  const ui = await filled();
  expect(ui.getByText('How do you want to pay?')).toBeTruthy();
  expect(ui.getByRole('radio', { name: 'Cash on delivery' }).props.accessibilityState).toMatchObject({ checked: true });
  expect(ui.getByRole('radio', { name: 'Card now' }).props.accessibilityState).toMatchObject({ checked: false });
  orderPacking(ui);
  await waitFor(() => expect(create).toHaveBeenCalled());
  expect(create.mock.calls[0][0].payment_method).toBe('cash');
});

test.each([false, undefined])('card_available %s shows no choice and sends no method', async (card_available) => {
  offers.mockResolvedValue([{ ...PARTNER, card_available }]);
  create.mockResolvedValue(ORDER);
  const ui = await filled();
  expect(ui.queryByText('How do you want to pay?')).toBeNull();
  expect(ui.queryByRole('radio', { name: 'Card now' })).toBeNull();
  expect(ui.getByText('Pay now (cash on delivery)')).toBeTruthy();
  orderPacking(ui);
  await waitFor(() => expect(mockNav.replace).toHaveBeenCalledWith('BoxOrderDetail', { id: 'o1' }));
  expect(create.mock.calls[0][0]).not.toHaveProperty('payment_method');
  expect(mockNav.navigate).not.toHaveBeenCalled();
});

test('choosing card orders with card and opens the bank page over the order', async () => {
  const ui = await filled();
  fireEvent.press(ui.getByRole('radio', { name: 'Card now' }));
  expect(ui.getByText('Pay now (card)')).toBeTruthy();
  expect(ui.queryByText(/in cash when it arrives/)).toBeNull();
  orderPacking(ui);
  await waitFor(() => expect(mockNav.navigate).toHaveBeenCalledWith('PaymentWebView',
    { checkoutUrl: URL, shipmentId: 'p1', orderId: 'o1' }));
  expect(create.mock.calls[0][0].payment_method).toBe('card');
  expect(mockCheckout.ordered).toHaveBeenCalledTimes(1);
  expect(mockNav.replace).toHaveBeenCalledWith('BoxOrderDetail', { id: 'o1' });
});

test('a bank page that is not https is not opened', async () => {
  create.mockResolvedValue(packed(payment({ checkout_url: 'http://pay.example.com' })));
  const ui = await filled();
  fireEvent.press(ui.getByRole('radio', { name: 'Card now' }));
  orderPacking(ui);
  await waitFor(() => expect(mockNav.replace).toHaveBeenCalled());
  expect(mockNav.navigate).not.toHaveBeenCalled();
});

test('card refused as not available goes back to cash', async () => {
  create.mockRejectedValueOnce(refusal('CARD_NOT_AVAILABLE'));
  const ui = await filled();
  fireEvent.press(ui.getByRole('radio', { name: 'Card now' }));
  orderPacking(ui);
  expect(await ui.findByText(/Card is not available right now/)).toBeTruthy();
  expect(mockCheckout.ordered).not.toHaveBeenCalled();
  expect((await ui.findByRole('radio', { name: 'Cash on delivery' }, WAIT)).props.accessibilityState)
    .toMatchObject({ checked: true });
  await waitFor(() => expect(offers).toHaveBeenCalledTimes(2), WAIT);
});

test('a screen left while ordering opens no bank page', async () => {
  let answered: (o: BoxOrder) => void = () => {};
  create.mockReturnValue(new Promise((r) => { answered = r; }));
  const ui = await filled();
  fireEvent.press(ui.getByRole('radio', { name: 'Card now' }));
  orderPacking(ui);
  ui.unmount();
  await act(async () => answered(packed(payment())));
  expect(mockCheckout.ordered).toHaveBeenCalledTimes(1);
  expect(mockNav.replace).not.toHaveBeenCalled();
  expect(mockNav.navigate).not.toHaveBeenCalled();
});

// ── Ready ────────────────────────────────────────────────────────────────────

const PRICE = {
  amount_cents: 12_500, currency: 'AED', gross_cents: 12_500, tier_discount_cents: 0, points_discount_cents: 0,
  points_spent: 0, price_held: true, transit_days: '30', rows: [], card_available: true,
};
const sentBoxes = (p: BoxPayment | null) => ({
  ...ORDER, boxes: ORDER.boxes.map((b) => ({ ...b, shipment_id: `s-${b.id}`, tracking_number: `AWB-${b.id}`, payment: p })),
});

async function readied() {
  const ui = render(<BoxReadyScreen route={{ params: { id: 'o1' } }} />);
  const type = (label: string, value: string) => fireEvent.changeText(ui.getByLabelText(label), value);
  await ui.findByLabelText('Box 1 weight (kg)');
  type('Box 1 weight (kg)', '20');
  type('Box 2 weight (kg)', '25');
  type("Receiver's full name", 'Ben');
  type("Receiver's phone number", '+639171234567');
  type("Receiver's street address", '45 Rizal Street');
  type("Receiver's city", 'Cebu');
  type("Receiver's ZIP", '6000');
  type('Declared Value (PHP) — for Customs', '15000');
  await ui.findByRole('button', { name: 'Confirm · AED 125.00' }, WAIT);
  return ui;
}
const confirm = (ui: ReturnType<typeof render>) =>
  fireEvent.press(ui.getByRole('button', { name: 'Confirm · AED 125.00' }));

test('a box paid by card goes to the bank page in place of the ready screen', async () => {
  ask.mockResolvedValue(PRICE);
  read.mockResolvedValueOnce(ORDER).mockResolvedValue(sentBoxes(payment()));
  const ui = await readied();
  expect(ui.getByRole('radio', { name: 'Cash at pickup' }).props.accessibilityState).toMatchObject({ checked: true });
  fireEvent.press(ui.getByRole('radio', { name: 'Card now' }));
  expect(ui.queryByText('Pay cash at pickup.')).toBeNull();
  confirm(ui);
  await waitFor(() => expect(mockNav.replace).toHaveBeenCalledWith('PaymentWebView',
    { checkoutUrl: URL, shipmentId: 's-b1', orderId: 'o1', confirm: { day: dayKey(new Date()), phone: '+639171234567' } }));
  expect(send.mock.calls[0][1].payment_method).toBe('card');
  expect(mockCheckout.ordered).toHaveBeenCalledWith({ currency: 'AED', totalCents: 12_500 });
});

test('a ready screen left while sending opens nothing', async () => {
  ask.mockResolvedValue(PRICE);
  read.mockResolvedValueOnce(ORDER).mockResolvedValue(sentBoxes(payment()));
  let answered: () => void = () => {};
  send.mockReturnValue(new Promise<void>((r) => { answered = r; }));
  const ui = await readied();
  fireEvent.press(ui.getByRole('radio', { name: 'Card now' }));
  confirm(ui);
  ui.unmount();
  await act(async () => answered());
  expect(read).toHaveBeenCalledTimes(2);
  expect(mockNav.replace).not.toHaveBeenCalled();
  expect(mockNav.goBack).not.toHaveBeenCalled();
});

test('a card booking that cannot be read lands on the order', async () => {
  ask.mockResolvedValue(PRICE);
  read.mockResolvedValueOnce(ORDER).mockRejectedValue(new Error('Network Error'));
  const ui = await readied();
  fireEvent.press(ui.getByRole('radio', { name: 'Card now' }));
  confirm(ui);
  await waitFor(() => expect(mockNav.goBack).toHaveBeenCalled());
  expect(ui.queryByText('Pay cash at pickup')).toBeNull();
});

test('a box already paid by card says so', async () => {
  ask.mockResolvedValue(PRICE);
  read.mockResolvedValueOnce(ORDER).mockResolvedValue(sentBoxes(payment({ status: 'paid' })));
  const ui = await readied();
  fireEvent.press(ui.getByRole('radio', { name: 'Card now' }));
  confirm(ui);
  expect(await ui.findByText('Paid by card')).toBeTruthy();
  expect(ui.queryByText('Pay cash at pickup')).toBeNull();
});

test('with an older server the ready screen is as today', async () => {
  ask.mockResolvedValue({ ...PRICE, card_available: undefined });
  const ui = await readied();
  expect(ui.queryByText('How do you want to pay?')).toBeNull();
  expect(ui.getByText('Pay cash at pickup.')).toBeTruthy();
  confirm(ui);
  await waitFor(() => expect(send).toHaveBeenCalled());
  expect(send.mock.calls[0][1]).not.toHaveProperty('payment_method');
});

// ── After the bank page ──────────────────────────────────────────────────────

const CONFIRM = { day: '2026-12-28', phone: '+639171234567' };

test('the bank page returns to the payment screen for a box order', () => {
  const nav = { replace: jest.fn(), goBack: jest.fn() };
  const ui = render(<PaymentWebViewScreen navigation={nav}
    route={{ params: { checkoutUrl: URL, shipmentId: 'p1', orderId: 'o1', confirm: CONFIRM } }} />);
  fireEvent(ui.UNSAFE_getByType('WebView' as any), 'navigationStateChange',
    { url: 'https://x.example.com/payment/return?shipment_id=p1' });
  expect(nav.replace).toHaveBeenCalledWith('BoxPayment', { orderId: 'o1', shipmentId: 'p1', confirm: CONFIRM });
});

test('without an order id the bank page returns as a booking does', () => {
  const nav = { replace: jest.fn(), goBack: jest.fn() };
  const ui = render(<PaymentWebViewScreen navigation={nav} route={{ params: { checkoutUrl: URL, shipmentId: 'p1' } }} />);
  fireEvent(ui.UNSAFE_getByType('WebView' as any), 'navigationStateChange',
    { url: 'https://x.example.com/payment/return?shipment_id=p1' });
  expect(nav.replace).toHaveBeenCalledWith('BookingConfirmationPending', { shipmentId: 'p1' });
});

describe('the payment screen', () => {
  beforeEach(() => jest.useFakeTimers());
  afterEach(() => jest.useRealTimers());
  const screen = (params: object = {}) =>
    render(<BoxPaymentScreen route={{ params: { orderId: 'o1', shipmentId: 'p1', ...params } }} />);
  const tick = (ms: number) => act(async () => { await jest.advanceTimersByTimeAsync(ms); });

  test('after the bank page the order is read until it is paid', async () => {
    read.mockResolvedValueOnce(packed(payment())).mockResolvedValue(packed(payment({ status: 'paid' })));
    const ui = screen();
    await tick(0);
    expect(mockNav.goBack).not.toHaveBeenCalled();
    await tick(2_000);
    // Packing ends on the order.
    expect(mockNav.goBack).toHaveBeenCalledTimes(1);
    expect(ui.queryByText('Booking Confirmed!')).toBeNull();
    await tick(10_000);
    expect(read).toHaveBeenCalledTimes(2);
  });

  const paidBox = { ...ORDER, boxes: [
    { ...ORDER.boxes[0], shipment_id: 's1', tracking_number: 'AWB-1', payment: payment({ status: 'paid' }) },
    ORDER.boxes[1],
  ] };

  test('a box just booked ends on the confirmation, once paid', async () => {
    const waiting = { ...paidBox, boxes: [{ ...paidBox.boxes[0], payment: payment() }, ORDER.boxes[1]] };
    read.mockResolvedValueOnce(waiting).mockResolvedValue(paidBox);
    const ui = screen({ shipmentId: 's1', confirm: CONFIRM });
    await tick(0);
    expect(ui.queryByText('Booking Confirmed!')).toBeNull();
    await tick(2_000);
    expect(ui.getByText('Booking Confirmed!')).toBeTruthy();
    expect(ui.getByText('AWB-1')).toBeTruthy();
    expect(ui.getByText('Paid by card')).toBeTruthy();
    expect(ui.getByText('AED 125.00')).toBeTruthy();
    expect(ui.UNSAFE_getByType('PinCard' as any).props).toMatchObject(
      { shipmentId: 's1', recipientPhone: CONFIRM.phone, autoIssue: true });
    expect(mockNav.goBack).not.toHaveBeenCalled();
  });

  test('a box paid later, from the order, goes back to it', async () => {
    read.mockResolvedValue(paidBox);
    screen({ shipmentId: 's1' });
    await tick(0);
    expect(mockNav.goBack).toHaveBeenCalledTimes(1);
  });

  test('after 60 seconds it stops and says so, also when reads fail', async () => {
    read.mockRejectedValueOnce(new Error('Network Error')).mockResolvedValue(packed(payment()));
    const ui = screen();
    await tick(58_000);
    expect(ui.queryByText(/still waiting/)).toBeNull();
    await tick(2_000);
    expect(ui.getByText("We're still waiting for your bank. We'll update this order when it answers.")).toBeTruthy();
    const reads = read.mock.calls.length;
    await tick(10_000);
    expect(read).toHaveBeenCalledTimes(reads);
  });

  test('leaving the screen stops the reading', async () => {
    read.mockResolvedValue(packed(payment()));
    const ui = screen();
    await tick(2_000);
    ui.unmount();
    const reads = read.mock.calls.length;
    await tick(10_000);
    expect(read).toHaveBeenCalledTimes(reads);
  });

  test.each([
    ['a payment that ran out', packed(payment({ status: 'not_paid' }), { state: 'cancelled' }), /If your bank took the money/],
    ['a box that is free again', { ...ORDER, packing: null }, /If your bank took the money/],
    ['a refund', packed(payment({ status: 'refunded' }), { state: 'cancelled' }), /on its way back to your card/],
    ['a change to cash', packed(payment({ method: 'cash', status: 'due' })), 'Pay AED 125.00 in cash'],
  ])('%s is said plainly', async (_, order, words) => {
    read.mockResolvedValue(order);
    const ui = screen();
    await tick(0);
    expect(ui.getByText(words)).toBeTruthy();
  });
});

// ── The order ────────────────────────────────────────────────────────────────

async function detail(order: BoxOrder) {
  read.mockResolvedValue(order);
  const ui = render(<BoxOrderDetailScreen route={{ params: { id: 'o1' } }} />);
  await ui.findByText('Your address');
  return ui;
}

test('closing the page shows Pay again and Change to cash', async () => {
  const ui = await detail(packed(payment()));
  expect(ui.getByText('Waiting for payment')).toBeTruthy();
  expect(ui.getByText(/Pay before \d/)).toBeTruthy();
  fireEvent.press(ui.getByRole('button', { name: 'Pay again' }));
  await waitFor(() => expect(mockNav.navigate)
    .toHaveBeenCalledWith('PaymentWebView', { checkoutUrl: URL, shipmentId: 'p1', orderId: 'o1' }));
  toCash.mockResolvedValue(packed(payment({ method: 'cash', status: 'due', checkout_url: null })));
  read.mockResolvedValue(packed(payment({ method: 'cash', status: 'due', checkout_url: null })));
  await waitFor(() => expect(ui.getByRole('button', { name: 'Change to cash' }).props.accessibilityState)
    .toMatchObject({ disabled: false }));
  fireEvent.press(ui.getByRole('button', { name: 'Change to cash' }));
  expect(await ui.findByText('Pay AED 125.00 in cash')).toBeTruthy();
  expect(toCash).toHaveBeenCalledWith('o1', 'p1');
  expect(ui.queryByRole('button', { name: 'Pay again' })).toBeNull();
});

test('a box waiting for payment has the same two buttons', async () => {
  const boxes = [{ ...ORDER.boxes[0], shipment_id: 's1', tracking_number: 'AWB-1', payment: payment() }, ORDER.boxes[1]];
  const ui = await detail({ ...ORDER, boxes });
  fireEvent.press(ui.getByRole('button', { name: 'Pay again' }));
  await waitFor(() => expect(mockNav.navigate)
    .toHaveBeenCalledWith('PaymentWebView', { checkoutUrl: URL, shipmentId: 's1', orderId: 'o1' }));
  expect(ui.getByRole('button', { name: 'Change to cash' })).toBeTruthy();
});

test('a payment that arrives while changing to cash says it is already paid', async () => {
  const ui = await detail(packed(payment()));
  toCash.mockRejectedValue(refusal('ALREADY_PAID'));
  read.mockResolvedValue(packed(payment({ status: 'paid' })));
  fireEvent.press(ui.getByRole('button', { name: 'Change to cash' }));
  expect(await ui.findByText(/already paid/)).toBeTruthy();
  expect(await ui.findByText('Paid by card')).toBeTruthy();
  expect(ui.queryByRole('button', { name: 'Change to cash' })).toBeNull();
});

test('the order shows Paid by card, or Pay AED 125.00 in cash', async () => {
  const card = await detail(packed(payment({ status: 'paid' })));
  expect(card.getByText('Paid by card')).toBeTruthy();
  expect(card.queryByText(/cash/i)).toBeNull();
  card.unmount();
  const cash = await detail(packed(payment({ method: 'cash', status: 'due' })));
  expect(cash.getByText('Pay AED 125.00 in cash')).toBeTruthy();
});

const oneBox = (p: BoxPayment, changes: Partial<BoxOrder> = {}): BoxOrder =>
  ({ ...ORDER, packing: null, boxes: [{ ...ORDER.boxes[0], shipment_id: 's1', payment: p }], ...changes });
const cashDue = payment({ method: 'cash', status: 'due' });

test.each([
  ['a box not yet picked up', oneBox(cashDue), 'Cash at pickup: AED 125.00'],
  ['a box picked up', oneBox(payment({ method: 'cash', status: 'paid' })), 'Paid in cash'],
  ['packing delivered', packed(payment({ method: 'cash', status: 'paid' }), { state: 'with_customer' }), 'Paid in cash'],
  ['a payment that ran out', oneBox(payment({ status: 'not_paid' })), 'Not paid. If your bank took the money, it goes back to your card by itself.'],
])('%s is said on the order', async (_, order, words) => {
  const ui = await detail(order);
  expect(ui.getByText(words)).toBeTruthy();
  expect(ui.queryByText(/Pay AED/)).toBeNull();
});

test.each([
  ['delivered packing still marked due', packed(cashDue, { state: 'with_customer' })],
  ['a cancelled order', oneBox(cashDue, { state: 'cancelled' })],
])('no cash is asked for on %s', async (_, order) => {
  const ui = await detail(order);
  expect(ui.queryByText(/Pay AED|Cash at pickup:|Paid in cash/)).toBeNull();
});

test('boxes sent together have one payment block', async () => {
  const boxes = ORDER.boxes.map((b) => ({ ...b, shipment_id: 's1', payment: payment() }));
  const ui = await detail({ ...ORDER, packing: null, boxes });
  expect(ui.getAllByRole('button', { name: 'Pay again' })).toHaveLength(1);
  expect(ui.getAllByRole('button', { name: 'Change to cash' })).toHaveLength(1);
  expect(ui.getAllByText(/Card payment of AED 125.00 is waiting/)).toHaveLength(1);
});

test('Pay again opens nothing when the payment no longer waits', async () => {
  const ui = await detail(packed(payment()));
  read.mockResolvedValue(packed(payment({ status: 'paid' })));
  fireEvent.press(ui.getByRole('button', { name: 'Pay again' }));
  expect(await ui.findByText('Paid by card')).toBeTruthy();
  expect(mockNav.navigate).not.toHaveBeenCalled();
});

test('a lost answer to Change to cash clears once the order says cash', async () => {
  const ui = await detail(packed(payment()));
  toCash.mockRejectedValue(new Error('Network Error'));
  read.mockResolvedValue(packed(cashDue));
  fireEvent.press(ui.getByRole('button', { name: 'Change to cash' }));
  expect(await ui.findByText('Pay AED 125.00 in cash')).toBeTruthy();
  await waitFor(() => expect(ui.queryByText('Network Error')).toBeNull());
});

test('a waiting payment is read again every 5 seconds, on return to the app and on pull', async () => {
  jest.useFakeTimers();
  const listen = jest.spyOn(AppState, 'addEventListener');
  const tick = (ms: number) => act(async () => { await jest.advanceTimersByTimeAsync(ms); });
  read.mockResolvedValue(packed(payment()));
  const ui = render(<BoxOrderDetailScreen route={{ params: { id: 'o1' } }} />);
  await tick(0);
  await tick(5_000);
  expect(read).toHaveBeenCalledTimes(2);
  await act(async () => { listen.mock.calls[listen.mock.calls.length - 1][1]('active'); });
  expect(read).toHaveBeenCalledTimes(3);
  await act(async () => { ui.UNSAFE_getByType(RefreshControl).props.onRefresh(); });
  expect(read).toHaveBeenCalledTimes(4);
  read.mockResolvedValue(packed(payment({ status: 'paid' })));
  await tick(5_000);
  await tick(20_000);
  expect(read).toHaveBeenCalledTimes(5);
  ui.unmount();
  listen.mockRestore();
  jest.useRealTimers();
});

test.each(['refunded', 'paid'] as const)('a cancelled card order, %s, says the money goes back', async (status) => {
  const ui = await detail(packed(payment({ status }), { state: 'cancelled' }));
  expect(ui.getByText('Paid by card, the money goes back to your card')).toBeTruthy();
  expect(ui.queryByRole('button', { name: 'Order again' })).toBeNull();
});

const UNPAID = packed(payment({ status: 'not_paid', checkout_url: null }), {
  state: 'cancelled', can_close: false, can_ready: false,
  packing: {
    ...ORDER.packing!, payment: payment({ status: 'not_paid' }),
    rows: [
      { label: 'Jumbo box', note: 'x 2', amount_cents: 5_000 },
      { label: 'Tape', note: 'x 3', amount_cents: 1_500 },
      { label: 'Delivery of packing', note: '', amount_cents: 1_000 },
    ],
  },
});

test('an unpaid order that ended offers Order again, filled in', async () => {
  create.mockResolvedValue(ORDER);
  const first = await filled();
  orderPacking(first);
  await waitFor(() => expect(create).toHaveBeenCalledTimes(1));
  const firstKey = create.mock.calls[0][0].idempotency_key;
  first.unmount();

  const ui = await detail(UNPAID);
  expect(ui.getByText('Not paid. If your bank took the money, it goes back to your card by itself.')).toBeTruthy();
  fireEvent.press(ui.getByRole('button', { name: 'Order again' }));
  const [name, params] = mockNav.replace.mock.calls[mockNav.replace.mock.calls.length - 1];
  expect(name).toBe('BoxOrder');
  ui.unmount();

  create.mockResolvedValue(ORDER);
  const again = render(<BoxOrderScreen route={{ params }} />);
  expect(await again.findByLabelText('2 of Jumbo box', {}, WAIT)).toBeTruthy();
  expect(again.getByLabelText('3 of Tape')).toBeTruthy();
  expect(again.getByDisplayValue('12 Marina Walk')).toBeTruthy();
  orderPacking(again);
  await waitFor(() => expect(create).toHaveBeenCalledTimes(2));
  expect(create.mock.calls[1][0].idempotency_key).not.toBe(firstKey);
  expect(create.mock.calls[1][0]).toMatchObject({
    carrier_id: 'c1', boxes: [{ size_id: 'jumbo', count: 2 }], extras: [{ id: 'tape', qty: 3 }],
    expected_total_cents: 7_500, idempotency_key: expect.any(String),
  });
});

test('Order again leaves out what is no longer offered', async () => {
  offers.mockResolvedValue([{ ...PARTNER, extras: [] }]);
  const ui = render(<BoxOrderScreen route={{ params: {
    prefill: PREFILL,
    again: { carrier_id: 'c1', origin_name: 'UAE', sizes: { jumbo: 1, gone: 2 }, extras: { Tape: 3 } },
  } }} />);
  expect(await ui.findByLabelText('1 of Jumbo box', {}, WAIT)).toBeTruthy();
  create.mockResolvedValue(ORDER);
  orderPacking(ui);
  await waitFor(() => expect(create).toHaveBeenCalled());
  expect(create.mock.calls[0][0]).toMatchObject({ boxes: [{ size_id: 'jumbo', count: 1 }], extras: [] });
});

test('an older server without the new fields looks as today', async () => {
  const ui = await detail({ ...ORDER, state: 'cancelled' });
  expect(ui.getByText('Cash on delivery')).toBeTruthy();
  expect(ui.queryByText(/card|not charged|in cash/i)).toBeNull();
  expect(ui.queryByRole('button', { name: /Pay again|Change to cash|Order again/ })).toBeNull();
});

test.each([
  [payment(), 'Waiting for payment'],
  [payment({ status: 'paid' }), 'Paid by card'],
])('the list says where a card payment stands', async (p, words) => {
  (listBoxOrders as jest.Mock).mockResolvedValue({ data: [packed(p)], total: 1 });
  const ui = render(<BoxOrdersScreen />);
  expect(await ui.findByText(words)).toBeTruthy();
});
