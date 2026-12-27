import { SELL_CLOSED } from "@/lib/invitations";

export type SellPageState =
  | { kind: "open"; company: string; steps: string[] }
  | { kind: "closed" | "failed"; sentence: string };

export async function sellPage(
  slug: string,
  lookUp: (slug: string) => Promise<{ company: string } | null>,
): Promise<SellPageState> {
  const closed: SellPageState = { kind: "closed", sentence: SELL_CLOSED };
  // Anything else is no company's short name, and must not reach the server's address.
  if (!/^[a-z0-9_-]+$/i.test(slug)) return closed;
  try {
    const found = await lookUp(slug);
    if (!found) return closed;
    return {
      kind: "open",
      company: found.company,
      steps: [
        "Sign in with your email address.",
        "Tell us your store's name and where it is.",
        `${found.company} checks your store. You can sell once it is approved.`,
      ],
    };
  } catch (err) {
    console.error("[sell] could not look up the company", err instanceof Error ? err.message : err);
    return { kind: "failed", sentence: "We could not load this page. Please try again in a moment." };
  }
}
