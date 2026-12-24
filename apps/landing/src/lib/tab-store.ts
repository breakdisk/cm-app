/**
 * JSON kept for as long as the browser tab lives. Where storage is refused
 * (some private modes) it is held in memory, which lasts until a reload.
 */
const memory = new Map<string, string>();

export function readTab(key: string): unknown {
  try {
    const raw = sessionStorage.getItem(key) ?? memory.get(key);
    return raw === undefined ? null : JSON.parse(raw);
  } catch {
    return null;
  }
}

export function writeTab(key: string, value: unknown): void {
  const raw = JSON.stringify(value);
  try {
    sessionStorage.setItem(key, raw);
    memory.delete(key);
  } catch {
    memory.set(key, raw);
  }
}

export function dropTab(key: string): void {
  memory.delete(key);
  try {
    sessionStorage.removeItem(key);
  } catch {
    // Nothing was stored there.
  }
}
