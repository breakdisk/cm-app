"use client";

import { useEffect } from "react";
import { Loader2 } from "lucide-react";

/**
 * The application form lives in the landing app, at /setup outside this portal's
 * basePath, so there is one form. A full load leaves the portal.
 */
export default function SetupPage() {
  useEffect(() => {
    window.location.replace("/setup?role=merchant");
  }, []);

  return (
    <main className="flex min-h-screen items-center justify-center" style={{ background: "#050810" }}>
      <p role="status" className="flex items-center gap-2 text-sm text-white/60">
        <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" /> Opening your application
      </p>
    </main>
  );
}
