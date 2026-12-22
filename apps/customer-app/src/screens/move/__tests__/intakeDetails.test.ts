import type { PhotoReading } from '../../../services/api/photoRead';
import {
  detailsFromReading, editField, mergeReading, missingDetails, needsZip, spokenGoesToCard, toPrefill, withProfile,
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
  });

  it('opens an empty card when nothing could be read', () => {
    const d = detailsFromReading(null, '');
    expect(d.kind).toBe('parcel');
    expect(missingDetails(d).map((m) => m.field)).toEqual([
      'sender.name', 'sender.phone', 'sender.address', 'sender.city', 'sender.zip',
      'receiver.name', 'receiver.phone', 'receiver.address', 'receiver.city', 'receiver.zip',
      'weightKg', 'dimensions',
    ]);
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

describe('what the booking needs', () => {
  it('asks for no zip code where there are none', () => {
    const d = detailsFromReading(reading({ receiver: { ...blank, city: 'Dubai' }, sender: { ...blank, country: 'AE' } }), '');
    expect(needsZip(d.sender)).toBe(false);
    expect(needsZip(d.receiver)).toBe(false);
    expect(missingDetails(d).map((m) => m.field)).not.toContain('receiver.zip');
    expect(needsZip({ ...d.receiver, city: 'Cebu' })).toBe(true);
  });

  it('asks no size of an envelope', () => {
    const d = detailsFromReading(reading({ kind: 'document' }), '');
    expect(missingDetails(d).map((m) => m.field)).not.toContain('dimensions');
  });
});

describe('mergeReading', () => {
  const start = () => detailsFromReading(full, '');

  it('replaces only the fields the new message names', () => {
    const d = mergeReading(start(), reading({ receiver: { ...blank, city: 'Davao' } }), 'change the city to Davao');
    expect(d.receiver).toEqual({ ...start().receiver, city: 'Davao' });
    expect(d.sender).toEqual(start().sender);
    expect(d).toMatchObject({ weightKg: '4.5', length: '40', pieces: 2 });
  });

  it('never clears anything with an empty reading', () => {
    expect(mergeReading(start(), reading({ kind: 'unclear' }), 'hmm')).toEqual(start());
    expect(mergeReading(start(), null, 'hmm')).toEqual(start());
  });

  it('keeps a hand-typed field when the answer only echoes what was sent', () => {
    const sent = start();
    const edited = editField(sent, 'receiver.city', 'Mandaue');
    // The reader repeats the value it was given as context: not a mention.
    const d = mergeReading(edited, reading({ receiver: { ...blank, city: 'Cebu', name: 'Benny' } }), 'call him Benny', sent);
    expect(d.receiver.city).toBe('Mandaue');
    expect(d.receiver.name).toBe('Benny');
  });

  it('replaces a hand-typed field when a later message names it', () => {
    const edited = editField(start(), 'receiver.city', 'Mandaue');
    const d = mergeReading(edited, reading({ receiver: { ...blank, city: 'Davao' } }), 'no, Davao', edited);
    expect(d.receiver.city).toBe('Davao');
  });

  it('keeps the kind of box unless the words change it', () => {
    const box = detailsFromReading(reading({ kind: 'balikbayan' }), 'balikbayan box');
    expect(mergeReading(box, reading({ kind: 'parcel' }), 'Maria, 0917 555 0100').kind).toBe('balikbayan');
    expect(mergeReading(box, reading({ kind: 'document' }), 'it is documents').kind).toBe('document');
  });

  it('takes the kind from a later reading when the first one had none', () => {
    const d = detailsFromReading(null, '');
    expect(mergeReading(d, reading({ kind: 'balikbayan' }), '').kind).toBe('balikbayan');
  });

  it('changes the piece count only when pieces are named', () => {
    expect(mergeReading(start(), reading({ pieces: 1 }), 'Maria').pieces).toBe(2);
    expect(mergeReading(start(), reading({ pieces: 3 }), 'three boxes').pieces).toBe(3);
    expect(mergeReading(start(), reading({ pieces: 1 }), 'actually just one box').pieces).toBe(1);
  });

  it('keeps the description unless new items are named', () => {
    const d = mergeReading(start(), reading({ description: 'Shoes', items: [{ name: 'shoes', qty: 1 }] }), 'shoes');
    expect(d.description).toBe('Shoes');
    expect(mergeReading(d, reading({ description: 'Contact details' }), 'Maria').description).toBe('Shoes');
  });

  it('picks up how a box should travel', () => {
    const d = mergeReading(start(), reading(), 'send it by air');
    expect(d.freight).toBe('air');
    expect(toPrefill(d).freight_mode).toBe('air');
  });
});

describe('the sender from the profile', () => {
  const profile = { name: 'Testa Mockford', phone: '+639000000001' };

  it('fills a sender the reading did not name, and marks it', () => {
    const d = withProfile(detailsFromReading(reading(), ''), profile);
    expect(d.sender).toMatchObject({ name: 'Testa Mockford', phone: '+639000000001' });
    expect(d.fromProfile).toEqual(['sender.name', 'sender.phone']);
  });

  it('leaves a named sender alone', () => {
    const d = withProfile(detailsFromReading(full, ''), profile);
    expect(d.sender.name).toBe('Ana Cruz');
    expect(d.fromProfile).toEqual([]);
  });

  it('drops the profile phone once someone else is named as sender', () => {
    const d = withProfile(detailsFromReading(reading(), ''), profile);
    const next = mergeReading(d, reading({ sender: { ...blank, name: 'Other Person' } }), 'from Other Person');
    expect(next.sender.name).toBe('Other Person');
    expect(next.sender.phone).toBe('');
    expect(next.fromProfile).toEqual([]);
  });

  it('unmarks a field the customer edits, and does not refill one they cleared', () => {
    const d = withProfile(detailsFromReading(reading(), ''), profile);
    const edited = editField(d, 'sender.phone', '');
    expect(edited.fromProfile).toEqual(['sender.name']);
  });
});
