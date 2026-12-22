import type { PhotoReading } from '../../../services/api/photoRead';
import { detailsFromReading, editField, mergeReading, type ShipmentDetails } from '../intakeDetails';
import { missingQuestion, readContext, replyText, understoodLine } from '../intakeChat';

const blank = { name: '', phone: '', address: '', city: '', country: '' };

function reading(over: Partial<PhotoReading> = {}): PhotoReading {
  return {
    kind: 'parcel', confidence: 0.9, pieces: 1, items: [], description: '', weight_kg: null,
    sender: { ...blank }, receiver: { ...blank }, ...over,
  };
}

const sender = { name: 'Testa Mockford', phone: '+639000000001', address: '1 Sample St', city: 'Makati', country: 'PH', postal_code: '0000' };
const receiver = { name: 'Sam Example', phone: '+639000000002', address: '2 Sample Ave', city: 'Cebu', country: 'PH', postal_code: '0001' };

const card = (r: Partial<PhotoReading>): ShipmentDetails => detailsFromReading(reading(r), '');

describe('missingQuestion', () => {
  it('asks for the receiver first, two or three things at a time', () => {
    const q = missingQuestion(card({ receiver: { ...blank, city: 'Dubai', country: 'AE' } }));
    expect(q.text).toBe("What is the receiver's name and contact number?");
    expect(q.asked).toEqual(['receiver.name', 'receiver.phone']);
  });

  it('then asks where they are', () => {
    const q = missingQuestion(card({ receiver: { ...blank, name: 'Sam Example', phone: '+639000000002' } }));
    expect(q.text).toBe("What is the receiver's address, city and zip code?");
  });

  it('combines the last of a party into one question', () => {
    const q = missingQuestion(card({ sender, receiver: { ...receiver, name: '', postal_code: '' } }));
    expect(q.text).toBe("What is the receiver's name and zip code?");
  });

  it('asks for the sender after the receiver, then the shipment', () => {
    expect(missingQuestion(card({ receiver })).text).toBe("What is the sender's name and contact number?");
    expect(missingQuestion(card({ sender, receiver })).text)
      .toBe('What does it weigh, and what size is it in centimetres (length, width and height)?');
    expect(missingQuestion(card({ sender, receiver, weight_kg: 2 })).text)
      .toBe('What size is it in centimetres (length, width and height)?');
  });

  it('says when there is nothing left to ask', () => {
    const q = missingQuestion(card({ sender, receiver, weight_kg: 2, dimensions_cm: { length: 1, width: 1, height: 1 } }));
    expect(q.asked).toEqual([]);
    expect(q.text).toContain('Yes, this is correct');
  });
});

describe('understoodLine', () => {
  it('says what the first reading gave', () => {
    expect(understoodLine(null, card({ receiver: { ...blank, city: 'Dubai' } }))).toBe('I have Dubai as the destination.');
    expect(understoodLine(null, card({ receiver: { ...blank, name: 'Sam', city: 'Cebu' }, weight_kg: 3 })))
      .toBe('I have Sam in Cebu as the receiver and a weight of 3 kg.');
  });

  it('says what a follow-up added', () => {
    const first = card({ receiver: { ...blank, city: 'Dubai' } });
    const next = mergeReading(first, reading({ receiver: { ...blank, name: 'Sam', phone: '+971500000000' } }), 'Sam');
    expect(understoodLine(first, next)).toBe("Got the receiver's name and contact number.");
  });

  it('says so when a follow-up added nothing', () => {
    const first = card({});
    expect(understoodLine(first, first)).toBe("I didn't catch a new detail in that.");
  });

  it('puts what was understood before the question', () => {
    expect(replyText(null, card({ receiver: { ...blank, city: 'Dubai', country: 'AE' } })).text)
      .toBe("I have Dubai as the destination. What is the receiver's name and contact number?");
  });
});

describe('readContext', () => {
  it('carries what was asked and the current values, under the reader’s names', () => {
    const d = card({ receiver: { ...blank, city: 'Cebu', postal_code: '0001' }, weight_kg: 2 });
    expect(readContext(d, ['receiver.name', 'receiver.zip', 'weightKg', 'dimensions'])).toEqual({
      asked: ['receiver.name', 'receiver.postal_code', 'weight_kg', 'dimensions_cm'],
      current: { 'receiver.city': 'Cebu', 'receiver.postal_code': '0001', weight_kg: '2' },
    });
  });

  it('bounds what a hand-typed field can send', () => {
    const d = editField(card({}), 'receiver.address', 'x'.repeat(5000));
    expect(readContext(d, []).current['receiver.address']).toHaveLength(200);
  });
});
