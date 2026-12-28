/** What saving the profile form has to do about the phone field. */
export type PhoneStep = "keep" | "remove" | "code";

/** The stored spelling: identity keeps "+" and digits only. */
function storedForm(raw: string): string {
  return `+${raw.replace(/\D/g, "")}`;
}

/** A new number needs a code; removing one, or leaving it as it is, does not. */
export function phoneStep(current: string | null, typed: string): PhoneStep {
  if (!typed.trim()) return current ? "remove" : "keep";
  return current && storedForm(typed) === storedForm(current) ? "keep" : "code";
}

/** The server's sentence, without the error-kind label in front of it. */
export function plainError(e: unknown, fallback: string): string {
  const message = (e as { message?: string } | null)?.message;
  return message?.replace(/^(Validation failed|Business rule violation|Conflict|Service unavailable): /, "") || fallback;
}
