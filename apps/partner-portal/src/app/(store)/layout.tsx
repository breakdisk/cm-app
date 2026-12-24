import type { ReactNode } from "react";
import { cookies } from "next/headers";
import { StoreShell } from "@/components/store/StoreShell";
import { COOKIE_LOS_ACCESS } from "@/lib/auth/los-cookies";
import { permissionsFromToken } from "@/lib/auth/session";

export default function StoreLayout({ children }: { children: ReactNode }) {
  const permissions = permissionsFromToken(cookies().get(COOKIE_LOS_ACCESS)?.value);
  return <StoreShell permissions={permissions}>{children}</StoreShell>;
}
