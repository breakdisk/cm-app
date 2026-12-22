/**
 * Read a photo from the Move prompt box — AI layer `POST /v1/agents/read-photo`.
 *
 * The kind of shipment, how many pieces, and the sender and receiver as
 * written on a label or note. Never throws: on failure the reading is null
 * and `failure` says why in the customer's words, and the caller opens the
 * same form empty, so a photo never blocks a booking.
 */
import { getAiClient } from './ai';

export interface ReadOutcome {
  reading: PhotoReading | null;
  /** Why there is no reading, said plainly; null when the read worked. */
  failure: string | null;
}

/** What went wrong, for the agent's line — specific enough to act on or report. */
export function readFailure(error: unknown): string {
  const e = error as { code?: string; message?: string; response?: { status?: number } } | null;
  const status = e?.response?.status;
  if (!status) {
    return e?.code === 'ECONNABORTED' || /timeout/i.test(e?.message ?? '')
      ? 'the reader took too long to answer'
      : "I couldn't reach the reader — check the connection";
  }
  switch (status) {
    case 401: return 'your sign-in has expired — sign in again';
    case 403: return 'reading is not switched on for this account';
    case 413: return 'that photo is too large to send';
    case 429: return 'too many tries in a minute — wait a moment';
    case 503: return "the reader couldn't make sense of it";
    default:  return status >= 400 && status < 500 ? `it was refused (error ${status})` : `the reader failed (error ${status})`;
  }
}

/** A photo is a bigger upload and a slower read than a sentence. */
export const PHOTO_READ_TIMEOUT_MS = 25_000;

export type PhotoKind = 'parcel' | 'document' | 'balikbayan' | 'load' | 'unclear';

export interface PhotoParty {
  name: string;
  phone: string;
  address: string;
  city: string;
  /** ISO-2, or empty. */
  country: string;
  /** ZIP or postal code as written, or empty. Older servers leave it out. */
  postal_code?: string;
}

/** One piece's outer size in centimetres, only when stated. */
export interface PhotoDimensions {
  length: number;
  width: number;
  height: number;
}

export interface PhotoReading {
  kind: PhotoKind;
  confidence: number;
  pieces: number;
  items: { name: string; qty: number }[];
  description: string;
  weight_kg: number | null;
  /** Older servers leave it out. */
  dimensions_cm?: PhotoDimensions | null;
  sender: PhotoParty;
  receiver: PhotoParty;
}

export async function readShipmentPhoto(
  imageBase64: string,
  mediaType: string,
  note: string,
  timeoutMs: number = PHOTO_READ_TIMEOUT_MS,
): Promise<ReadOutcome> {
  try {
    const response = await getAiClient().post<{ data: PhotoReading }>(
      '/v1/agents/read-photo',
      { image_base64: imageBase64, media_type: mediaType, note },
      { timeout: timeoutMs },
    );
    const reading = response.data?.data ?? null;
    return { reading, failure: reading ? null : 'the reader sent nothing back' };
  } catch (e) {
    return { reading: null, failure: readFailure(e) };
  }
}

/** A spoken request reads quicker than a photo but still waits on the model. */
export const MESSAGE_READ_TIMEOUT_MS = 20_000;

/** What the agent had just asked and what the card held, so a short answer
 *  can be placed. A server that does not know the field ignores it. */
export interface ReadContext {
  asked: string[];
  current: Record<string, string>;
}

/**
 * The same reading from what the customer said or typed —
 * AI layer `POST /v1/agents/read-message`. Never throws; see ReadOutcome.
 */
export async function readShipmentMessage(
  text: string,
  context?: ReadContext,
  timeoutMs: number = MESSAGE_READ_TIMEOUT_MS,
): Promise<ReadOutcome> {
  const trimmed = text.trim();
  if (!trimmed) return { reading: null, failure: 'nothing was said' };
  try {
    const response = await getAiClient().post<{ data: PhotoReading }>(
      '/v1/agents/read-message',
      context ? { text: trimmed, context } : { text: trimmed },
      { timeout: timeoutMs },
    );
    const reading = response.data?.data ?? null;
    return { reading, failure: reading ? null : 'the reader sent nothing back' };
  } catch (e) {
    return { reading: null, failure: readFailure(e) };
  }
}
