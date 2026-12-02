import { classifyIntent, parsePrompt, readWeightKg } from '../parsePrompt';
import { describeParcel, parcelKind, parcelPrefill, stillNeeded, PARCEL_MAX_KG } from '../parcelIntent';
import { quoteProblem } from '../quoteError';

describe('the field sentence: "I want to send parcel 1 kg going to Dubai from Abudhabi"', () => {
  const sentence = 'I want to send parcel 1 kg going to Dubai from Abudhabi';
  const p = parsePrompt(sentence);

  test('the request phrase is not read as a destination', () => {
    expect(p.to).toBe('Dubai');
    expect(p.from).toBe('Abudhabi');
  });

  test('the weight is read, and kept out of the item name', () => {
    expect(p.weightKg).toBe(1);
    expect(p.items).toEqual([{ name: 'parcel', qty: 1 }]);
  });

  test('offline, it reads as a booking, so the parcel steps show before the server answers', () => {
    expect(classifyIntent(sentence, false)).toBe('book');
  });

  test('it is a parcel, so it goes to the parcel booking', () => {
    expect(parcelKind(sentence, p.items.map((i) => i.name), p.weightKg)).toBe('parcel');
  });

  test('the booking opens with only what was said, and says what is still needed', () => {
    const prefill = parcelPrefill('parcel', p);
    expect(prefill).toEqual({ kind: 'parcel', from_city: 'Abudhabi', to_city: 'Dubai', weight_kg: 1 });
    expect(describeParcel(prefill)).toBe('Parcel · 1 kg · Abudhabi → Dubai');
    expect(stillNeeded(prefill)).toEqual(['pickup street', 'drop-off street', 'who receives it']);
  });
});

describe('noise before the request phrase', () => {
  test('a stray keystroke does not turn the request into the destination', () => {
    const p = parsePrompt('GI want to send parcel 1 kg going to Dubai from Abudhabi');
    expect(p.to).toBe('Dubai');
    expect(p.from).toBe('Abudhabi');
    expect(p.weightKg).toBe(1);
  });

  test('the last "to" is the destination when no origin is given', () => {
    expect(parsePrompt('pls i want to send a parcel to Dubai').to).toBe('Dubai');
  });
});

describe('readWeightKg', () => {
  test.each([
    ['1 kg', 1],
    ['1.5kg', 1.5],
    ['2,5 kgs', 2.5],
    ['3 kilos', 3],
    ['500 g', 0.5],
    ['250 grams', 0.25],
  ])('%s', (text, kg) => {
    expect(readWeightKg(text)).toBe(kg);
  });

  test('words that only start like a unit are not weights', () => {
    expect(readWeightKg('2 glasses and 4 kilometers away')).toBeUndefined();
  });
});

describe('parcelKind', () => {
  test('documents and envelopes', () => {
    expect(parcelKind('Send my contract to the bank')).toBe('document');
    expect(parcelKind('two envelopes to Makati')).toBe('document');
  });

  test('a balikbayan box is the box service whatever it weighs', () => {
    expect(parcelKind('balikbayan box to Cebu', [], 60)).toBe('balikbayan');
  });

  test('over the parcel limit, a package is a load for a vehicle', () => {
    expect(parcelKind('a package to Dubai', [], PARCEL_MAX_KG + 1)).toBeNull();
  });

  test('furniture is not a parcel', () => {
    expect(parcelKind('Sofa and 2 boxes to my new place Saturday')).toBeNull();
    expect(parcelKind('Two pallets to the warehouse Thursday')).toBeNull();
  });

  test('the server reading adds item names to look at', () => {
    expect(parcelKind('ship this to Dubai', ['parcel'])).toBe('parcel');
  });

  test('a street with a number is read as the street line, not the city', () => {
    expect(parcelPrefill('parcel', { from: '12 Elm St', to: 'Dubai' })).toEqual({
      kind: 'parcel', from_line: '12 Elm St', to_city: 'Dubai',
    });
  });
});

describe('quoteProblem', () => {
  const raw =
    'Business rule violation: carrier quote returned 422 Unprocessable Entity: ' +
    '{"error":{"code":"BUSINESS_RULE_VIOLATION","message":"Business rule violation: No listed vehicle is available right now that can carry 1 kg"}}';

  test('no raw JSON reaches the customer', () => {
    expect(quoteProblem(raw)).toEqual({ text: 'No vehicle is free for this load right now.', noVehicle: true });
  });

  test('any other refusal shows its innermost message', () => {
    expect(quoteProblem('{"error":{"message":"Business rule violation: distance out of range"}}'))
      .toEqual({ text: 'Distance out of range', noVehicle: false });
  });

  test('a plain message is kept', () => {
    expect(quoteProblem('Network Error')).toEqual({ text: 'Network Error', noVehicle: false });
  });
});
