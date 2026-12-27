import { Alert, AuthCard } from "@/components/auth-card";
import { SellSignIn } from "@/components/sell-sign-in";
import { vendorSignup } from "@/lib/identity-client";
import { sellPage } from "@/lib/sell-page";

export const dynamic = "force-dynamic";

export default async function SellPage({ params }: { params: { company: string } }) {
  const page = await sellPage(params.company, vendorSignup);

  return (
    <AuthCard>
      {page.kind !== "open" ? (
        <Alert>{page.sentence}</Alert>
      ) : (
        <>
          <h1 className="mb-4 text-2xl font-bold text-white font-heading">Sell with {page.company}</h1>
          <ol className="mb-6 list-decimal space-y-2 ps-5 text-sm text-white/70">
            {page.steps.map((step) => <li key={step}>{step}</li>)}
          </ol>
          <SellSignIn slug={params.company} />
        </>
      )}
    </AuthCard>
  );
}
