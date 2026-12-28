/** A refused driver registration in words; `step` says which half failed. */
export function driverRefusal(step: string, status: number, body: string): string {
  let error: { code?: string; message?: string } | undefined;
  try {
    error = JSON.parse(body)?.error;
  } catch {
    // Not JSON: the status is all there is to say.
  }
  // The gateway's own sentence for a company that cannot take new orders.
  if (error?.code === "COMPANY_RESTRICTED" && error.message) return error.message;
  if (status === 403) return "You don't have permission to do this.";
  return `${step}: ${error?.message || status}`;
}
