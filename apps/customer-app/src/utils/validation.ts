export function validatePhone(phone: string): boolean {
  const cleaned = phone.replace(/\D/g, '');
  return cleaned.length >= 10 && cleaned.length <= 15;
}

export function validateEmail(email: string): boolean {
  const re = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;
  return re.test(email);
}

export function validateWeight(weight: number, mode: 'standard' | 'air' | 'sea'): boolean {
  if (weight <= 0) return false;
  const limits = { standard: 50, air: 100, sea: 100 };
  return weight <= limits[mode];
}

/** ₱10 million: above this it is a typing slip, not a box. */
const MAX_DECLARED_PESOS = 10_000_000;

/** A typed peso amount in centavos ("15,000.50"), or null when it is not one. */
export function declaredValueCents(text: string): number | null {
  const t = text.trim();
  // Commas only as thousands separators, so "1500,50" is refused, not read as 150050.
  if (!/^(\d+|\d{1,3}(,\d{3})+)(\.\d{1,2})?$/.test(t)) return null;
  const pesos = Number(t.replace(/,/g, ''));
  return pesos > 0 && pesos <= MAX_DECLARED_PESOS ? Math.round(pesos * 100) : null;
}

export function validateCOD(amount: number): boolean {
  return amount > 0;
}

export function validateAddress(address: string): boolean {
  return address && address.trim().length >= 5;
}

export function validateRecipientName(name: string): boolean {
  return name && name.trim().length >= 2;
}
