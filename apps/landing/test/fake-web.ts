/** A tab's storage and a scripted server, for the ordering tests. */
export function freshTab(): Map<string, string> {
  const held = new Map<string, string>();
  Object.defineProperty(globalThis, "sessionStorage", {
    configurable: true,
    value: {
      getItem: (k: string) => held.get(k) ?? null,
      setItem: (k: string, v: string) => void held.set(k, v),
      removeItem: (k: string) => void held.delete(k),
    },
  });
  return held;
}

export interface Call {
  method: string;
  path: string;
  body: unknown;
  token: string | null;
}

type Answer = Response | Error;

/** Every request is recorded; `answer` decides what comes back, an Error meaning no answer at all. */
export function fakeServer(answer: (call: Call) => Answer): Call[] {
  const calls: Call[] = [];
  globalThis.fetch = async (input, init) => {
    const call: Call = {
      method: init?.method ?? "GET",
      path: new URL(String(input)).pathname,
      body: init?.body ? JSON.parse(String(init.body)) : undefined,
      token: new Headers(init?.headers).get("Authorization"),
    };
    calls.push(call);
    const out = answer(call);
    if (out instanceof Error) throw out;
    return out;
  };
  return calls;
}

export const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });
export const text = (body: string, status: number) => new Response(body, { status });
