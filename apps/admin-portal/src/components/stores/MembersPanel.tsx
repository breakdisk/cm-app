"use client";
import { useTranslations } from "next-intl";
import type { Member, Store } from "@/lib/api/stores";
import type { TenantUser } from "@/lib/api/identity";
import type { storeAccess } from "@/lib/stores/access";
import { InviteMember } from "./InviteMember";
import { LinkMember } from "./LinkMember";
import { Empty, LoadFailure, Loading, Panel, useDates, type useLoad } from "./ui";

export function MembersPanel({
  store, members, users, access, onLinked,
}: {
  store: Store;
  members: ReturnType<typeof useLoad<Member[]>>;
  users?: TenantUser[];
  access: ReturnType<typeof storeAccess>;
  onLinked: () => void;
}) {
  const t = useTranslations("stores");
  const date = useDates();

  return (
    <Panel title={t("membersTitle")}>
      {members.failure ? <LoadFailure failure={members.failure} onRetry={members.reload} /> : null}
      {members.loading && !members.data && <Loading />}
      {members.data?.length === 0 && <Empty>{t("noMembers")}</Empty>}
      <ul className="divide-y divide-glass-border">
        {members.data?.map((m) => {
          const user = users?.find((u) => u.id === m.user_id);
          return (
            <li key={`${m.user_id}:${m.role}`} className="py-3">
              <p className="break-words text-sm text-white">
                {user ? `${user.first_name} ${user.last_name}` : <bdi className="font-mono text-xs">{m.user_id}</bdi>}
              </p>
              <p className="break-words text-xs text-white/50">
                {t(`role.${m.role}`)}
                {user && <> · <bdi>{user.email}</bdi></>}
              </p>
              <p className="text-xs text-white/40">{t("linkedOn", { date: date(m.linked_at) })}</p>
            </li>
          );
        })}
      </ul>

      {store.status !== "offboarded" && (
        <div className="mt-4 space-y-4 border-t border-glass-border pt-4">
          {access.inviteUser && <InviteMember store={store} canInviteRider={access.inviteRider} onLinked={onLinked} />}
          <LinkMember store={store} users={users} onLinked={onLinked} />
        </div>
      )}
    </Panel>
  );
}
