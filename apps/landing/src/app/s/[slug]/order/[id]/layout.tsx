import type { Metadata } from "next";

// One customer's order: never for a search engine.
export const metadata: Metadata = { title: "Your order", robots: { index: false, follow: false } };

export default function OrderLayout({ children }: { children: React.ReactNode }) {
  return children;
}
