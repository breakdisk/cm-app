import type { PhotoReading } from '../../../services/api/photoRead';
import {
  detailsFromReading, missingDetails, missingLine, spokenGoesToCard, toPrefill,
} from '../intakeDetails';

const blank = { name: '', phone: '', address: '', city: '', country: '' };

function reading(over: Partial<PhotoReading> = {}): PhotoReading {
  return {
    kind: 'parcel', confidence: 0.9, pieces: 1, items: [], description: '', weight_kg: null,
    sender: { ...blank }, receiver: { ...blank }, ...over,
  };
}

const full = reading({
  pieces: 2,
  weight_kg: 4.5,
  dimensions_cm: { length: 40, width: 30, height: 20 },
  sender: { name: 'Ana Cruz', phone: '+971501234567', address: 'Villa 12, Khalifa City', city: 'Abu Dhabi', country: 'AE', postal_code: '00000' },
  receiver: { name: 'Ben Reyes', phone: '+639171234567', address: '45 Rizal St', city: 'Cebu', country: 'PH', postal_code: '6000' },
});

describe('detailsFromReading', () => {
  it('carries every field the reading has, zip and size included', () => {
    const d = detailsFromReading(full, '');
    expect(d.sender).toEqual({ name: 'Ana Cruz', phone: '+971501234567', address: 'Villa 12, Khalifa City', city: 'Abu Dhabi', country: 'AE', zip: '00000' });
    expect(d.receiver.zip).toBe('6000');
    expect(d).toMatchObject({ pieces: 2, weightKg: '4.5', length: '40', width: '30', height: '20' });
    expect(missingDetails(d)).toEqual([]);
    expect(missingLine(d)).toBe('Everything the booking needs is here.');
  });

  it('opens an empty card when nothing could be read, and says what is blank', () => {
    const d = detailsFromReading(null, '');
    expect(d.kind).toBe('parcel');
    expect(missingDetails(d)).toHaveLength(12);
    expect(missingLine(d)).toBe('Still blank: sender name, sender address, sender city and 9 more.');
  });

  it('fills the route from what was said only where the reading left it blank', () => {
    const d = detailsFromReading(reading({ receiver: { ...blank, city: 'Cebu' } }), 'send a parcel from Makati to Davao 2 kg');
    expect(d.sender.city).toBe('Makati');
    expect(d.receiver.city).toBe('Cebu');
    expect(d.weightKg).toBe('2');
  });

  it('works with a server that does not send zip or size yet', () => {
    const d = detailsFromReading(reading({ sender: { ...blank, name: 'Ana' } }), '');
    expect(d.sender.zip).toBe('');
    expect(d.length).toBe('');
  });

  it('sends a balikbayan box to the Philippines unless the label says otherwise', () => {
    expect(detailsFromReading(reading({ kind: 'balikbayan' }), '').receiver.country).toBe('PH');
  });
});

describe('toPrefill', () => {
  it('fills the booking form with exactly what was confirmed', () => {
    const d = detailsFromReading(full, '');
    d.sender.zip = ' 1630 ';
    d.weightKg = '5,25';
    expect(toPrefill(d)).toEqual({
      kind: 'parcel', pieces: 2, weight_kg: 5.25, length_cm: 40, width_cm: 30, height_cm: 20,
      from_name: 'Ana Cruz', from_phone: '+971501234567', from_line: 'Villa 12, Khalifa City', from_city: 'Abu Dhabi', from_country: 'AE', from_zip: '1630',
      to_name: 'Ben Reyes', to_phone: '+639171234567', to_line: '45 Rizal St', to_city: 'Cebu', to_country: 'PH', to_zip: '6000',
    });
  });

  it('leaves out blanks and junk instead of sending them', () => {
    const d = detailsFromReading(null, '');
    d.sender.country = 'Philippines';
    d.length = 'abc';
    expect(toPrefill(d)).toEqual({ kind: 'parcel' });
  });
});

describe('spokenGoesToCard', () => {
  it('shows the card for parcels, documents and boxes only', () => {
    expect(spokenGoesToCard(reading({ kind: 'document' }))).toBe(true);
    expect(spokenGoesToCard(reading({ kind: 'load' }))).toBe(false);
    expect(spokenGoesToCard(reading({ kind: 'unclear' }))).toBe(false);
    expect(spokenGoesToCard(null)).toBe(false);
  });

  it('shows the card for a half-heard request that named a person or a place', () => {
    expect(spokenGoesToCard(reading({ kind: 'unclear', receiver: { ...blank, city: 'Dubai' } }))).toBe(true);
    expect(spokenGoesToCard(reading({ kind: 'unclear', sender: { ...blank, name: 'Ana' } }))).toBe(true);
    expect(spokenGoesToCard(reading({ kind: 'load', receiver: { ...blank, city: 'Dubai' } }))).toBe(false);
  });
});
