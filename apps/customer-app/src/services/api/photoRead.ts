/**
 * Read a photo from the Move prompt box — AI layer `POST /v1/agents/read-photo`.
 *
 * The kind of shipment, how many pieces, and the sender and receiver as
 * written on a label or note. Returns null on any failure: the caller opens
 * the same form empty, so a photo never blocks a booking.
 */
import { getAiClient } from './ai';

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
): Promise<PhotoReading | null> {
  try {
    const response = await getAiClient().post<{ data: PhotoReading }>(
      '/v1/agents/read-photo',
      { image_base64: imageBase64, media_type: mediaType, note },
      { timeout: timeoutMs },
    );
    return response.data?.data ?? null;
  } catch {
    return null;
  }
}

/** A spoken request reads quicker than a photo but still waits on the model. */
export const MESSAGE_READ_TIMEOUT_MS = 20_000;

/**
 * The same reading from what the customer said or typed —
 * AI layer `POST /v1/agents/read-message`. Null on any failure: the caller
 * falls back to the on-device parse.
 */
export async function readShipmentMessage(
  text: string,
  timeoutMs: number = MESSAGE_READ_TIMEOUT_MS,
): Promise<PhotoReading | null> {
  const trimmed = text.trim();
  if (!trimmed) return null;
  try {
    const response = await getAiClient().post<{ data: PhotoReading }>(
      '/v1/agents/read-message',
      { text: trimmed },
      { timeout: timeoutMs },
    );
    return response.data?.data ?? null;
  } catch {
    return null;
  }
}
