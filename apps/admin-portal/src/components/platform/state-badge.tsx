import { useTranslations } from "next-intl";
import { NeonBadge, type BadgeVariant } from "@/components/ui/neon-badge";
import type { CompanyState } from "@/lib/platform/view";

const VARIANT: Record<CompanyState, BadgeVariant> = {
  draft: "muted",
  under_review: "amber",
  rejected: "red",
  active: "green",
  restricted: "amber",
  closed: "red",
};

export function StateBadge({ state }: { state: CompanyState }) {
  const t = useTranslations("platform.state");
  return <NeonBadge variant={VARIANT[state]}>{t(state)}</NeonBadge>;
}
