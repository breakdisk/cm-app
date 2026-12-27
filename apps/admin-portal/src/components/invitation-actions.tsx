"use client";
/** Inviting, sending again and cancelling, shared by the Team tab and the Vendors page. */
import { useState, type ReactNode } from "react";
import { ConfirmDialog, Dialog } from "@/components/dialog";
import { InviteLink } from "@/components/invite-link";
import { teamApi, type IssuedInvitation, type Invitation } from "@/lib/api/team";
import { inviteMessage, joinLink } from "@/lib/team/view";

export function useInvitationActions(company: string, onChanged: () => void) {
  const [issued, setIssued] = useState<IssuedInvitation | null>(null);
  const [resending, setResending] = useState<Invitation | null>(null);
  const [cancelling, setCancelling] = useState<Invitation | null>(null);

  const shown = (result: IssuedInvitation) => {
    setIssued(result);
    onChanged();
  };

  let dialogs: ReactNode = null;
  if (issued) {
    const { invitation, token } = issued;
    const link = joinLink(window.location.origin, token);
    dialogs = (
      <Dialog title={`Invitation for ${invitation.email}`} onClose={() => setIssued(null)}>
        <InviteLink
          link={link}
          message={inviteMessage({
            firstName: invitation.first_name ?? "",
            company,
            role: invitation.role,
            email: invitation.email,
            link,
          })}
          onDone={() => setIssued(null)}
        />
      </Dialog>
    );
  } else if (resending) {
    dialogs = (
      <ConfirmDialog
        title="Send again?"
        body={`We make a new link for ${resending.email}. The old link stops working.`}
        confirmLabel="Make a new link"
        onClose={() => setResending(null)}
        onConfirm={async () => {
          const result = await teamApi.renew(resending.id);
          setResending(null);
          // The renewed answer may leave out what the list already knows.
          shown({ token: result.token, invitation: { ...resending, ...result.invitation } });
        }}
      />
    );
  } else if (cancelling) {
    dialogs = (
      <ConfirmDialog
        title="Cancel this invitation?"
        body={`The link for ${cancelling.email} stops working.`}
        confirmLabel="Cancel invitation"
        danger
        onClose={() => setCancelling(null)}
        onConfirm={async () => {
          await teamApi.cancel(cancelling.id);
          setCancelling(null);
          onChanged();
        }}
      />
    );
  }

  return { dialogs, shown, sendAgain: setResending, cancel: setCancelling };
}
