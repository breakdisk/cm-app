import type { Metadata } from "next";
import { getTranslations } from "next-intl/server";

export const metadata: Metadata = {
  title: "Back to the app | CargoMarket",
  robots: { index: false, follow: false },
};

/**
 * Where the bank's card page sends the customer. The app usually takes over
 * before this is seen. Arriving here says nothing about the money (a failed
 * payment ends here too), so the page never says "paid".
 */
export default async function PaymentReturnPage() {
  const t = await getTranslations("paymentReturn");
  return (
    <main className="flex min-h-screen items-center justify-center bg-[#050810] px-4">
      <div className="w-full max-w-md rounded-2xl border border-white/[0.08] bg-white/[0.03] p-8 text-center">
        <h1 className="mb-2 text-xl font-bold text-white">{t("title")}</h1>
        <p className="text-sm text-white/70">{t("text")}</p>
      </div>
    </main>
  );
}
