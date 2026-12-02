import type { PhotoReading } from '../../../services/api/photoRead';
import { describeParty, describePhotoKind, handOffPhoto, routePhoto, takePhoto } from '../photoIntent';
import { stillNeededLine } from '../parcelIntent';

const blank = { name: '', phone: '', address: '', city: '', country: '' };

function reading(over: Partial<PhotoReading> = {}): PhotoReading {
  return {
    kind: 'parcel', confidence: 0.9, pieces: 1, items: [], description: '', weight_kg: null,
    sender: { ...blank }, receiver: { ...blank }, ...over,
  };
}

describe('routePhoto', () => {
  it('fills sender, receiver and pieces from a label', () => {
    const r = routePhoto(reading({
      pieces: 3,
      weight_kg: 4.5,
      sender: { name: 'Ana Cruz', phone: '+971501234567', address: 'Villa 12, Khalifa City', city: 'Abu Dhabi', country: 'AE' },
      receiver: { name: 'Ben Reyes', phone: '+639171234567', address: '45 Rizal St', city: 'Cebu', country: 'PH' },
    }), '');
    expect(r.to).toBe('booking');
    if (r.to !== 'booking') return;
    expect(r.read).toBe(true);
    expect(r.prefill).toMatchObject({
      kind: 'parcel', pieces: 3, weight_kg: 4.5,
      from_name: 'Ana Cruz', from_phone: '+971501234567', from_city: 'Abu Dhabi', from_country: 'AE',
      to_name: 'Ben Reyes', to_phone: '+639171234567', to_line: '45 Rizal St', to_city: 'Cebu', to_country: 'PH',
    });
  });

  it('keeps the kind the photo shows', () => {
    const r = routePhoto(reading({ kind: 'balikbayan' }), 'send this');
    expect(r.to === 'booking' && r.prefill.kind).toBe('balikbayan');
  });

  it('opens the form empty when the photo could not be read', () => {
    const r = routePhoto(null, '');
    expect(r).toEqual({ to: 'booking', prefill: { kind: 'parcel' }, read: false });
  });

  it('still uses the typed note when the photo could not be read', () => {
    const r = routePhoto(null, 'balikbayan box to Cebu');
    expect(r.to).toBe('booking');
    if (r.to !== 'booking') return;
    expect(r.prefill.kind).toBe('balikbayan');
    expect(r.prefill.to_city).toBe('Cebu');
    expect(r.prefill.to_name).toBeUndefined();
  });

  it('does not count an unclear photo as read', () => {
    const r = routePhoto(reading({ kind: 'unclear' }), '');
    expect(r.to === 'booking' && r.read).toBe(false);
  });

  it('never lets typed text overwrite a city on the label', () => {
    const r = routePhoto(reading({ receiver: { ...blank, city: 'Davao' } }), 'parcel to Cebu');
    expect(r.to === 'booking' && r.prefill.to_city).toBe('Davao');
  });

  it('sends goods to move to the vehicle plan', () => {
    const r = routePhoto(reading({
      kind: 'load', items: [{ name: 'sofa', qty: 1 }, { name: 'boxes', qty: 6 }],
      sender: { ...blank, city: 'Dubai Marina' }, receiver: { ...blank, city: 'JLT' },
    }), '');
    expect(r.to).toBe('plan');
    if (r.to !== 'plan') return;
    expect(r.parsed.items).toEqual([{ name: 'sofa', qty: 1 }, { name: 'boxes', qty: 6 }]);
    expect(r.parsed.from).toBe('Dubai Marina');
    expect(r.parsed.to).toBe('JLT');
  });
});

describe('photo hand-off', () => {
  it('is read once', () => {
    handOffPhoto({ uri: 'file://a.jpg', base64: 'AAAA', mediaType: 'image/jpeg' });
    expect(takePhoto()?.uri).toBe('file://a.jpg');
    expect(takePhoto()).toBeNull();
  });
});

describe('describe', () => {
  it('names the kind and the pieces', () => {
    expect(describePhotoKind(reading({ pieces: 3 }))).toBe('Parcel · 3 pieces');
  });
  it('says when a party is not on the photo', () => {
    expect(describeParty(blank)).toBe('Not on the photo — you add it next');
    expect(describeParty({ ...blank, name: 'Ana', city: 'Abu Dhabi' })).toBe('Ana · Abu Dhabi');
  });
});

describe('stillNeededLine', () => {
  it('lists what is missing, and says nothing when nothing is', () => {
    expect(stillNeededLine({ kind: 'parcel', from_line: 'a', from_city: 'b', to_line: 'c', to_city: 'd' }))
      .toBe('Still needed: weight, who receives it.');
    expect(stillNeededLine({
      kind: 'parcel', from_line: 'a', from_city: 'b', to_line: 'c', to_city: 'd', weight_kg: 1, to_name: 'Ben', to_phone: '+971559876543',
    })).toBe('');
  });
});
