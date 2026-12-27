import type { ReactNode } from "react";

/** Shown in place of a page the person may not open. */
export function NoAccess({
  unchecked = false, title, hint, action,
}: {
  unchecked?: boolean;
  title?: string;
  hint?: string;
  action?: ReactNode;
}) {
  return (
    <div role="alert" className="glass mx-auto max-w-md rounded-2xl p-6 text-center">
      <p className="text-base font-semibold text-white">
        {title ?? (unchecked ? "We couldn't check your access" : "You don't have access to this page")}
      </p>
      <p className="mt-2 text-sm text-white/50">
        {hint ?? (unchecked ? "Reload the page to try again." : "Ask your company admin if you need it.")}
      </p>
      {action && <div className="mt-4 flex flex-wrap justify-center gap-2">{action}</div>}
    </div>
  );
}
