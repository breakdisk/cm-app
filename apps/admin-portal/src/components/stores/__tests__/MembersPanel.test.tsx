import { describe, expect, it } from "@jest/globals";
import { renderToStaticMarkup } from "react-dom/server";
import { NextIntlClientProvider } from "next-intl";
import type { Store } from "@/lib/api/stores";
import en from "../../../../messages/en.json";
import { MembersPanel } from "../MembersPanel";

const members = [{ user_id: "u1", role: "store_clerk" as const, linked_at: "2026-12-01T00:00:00Z" }];
const users = [{ id: "u1", first_name: "Ana", last_name: "Cruz", email: "a@x.test", is_active: true, roles: [] }];

describe("MembersPanel", () => {
  it("offers to remove each member, naming the person, even at an offboarded store", () => {
    const html = renderToStaticMarkup(
      <NextIntlClientProvider locale="en" messages={en} timeZone="UTC">
        <MembersPanel
          store={{ carrier_id: "c", name: "Corner", status: "offboarded" } as unknown as Store}
          members={{ data: members, loading: false, failure: undefined, reload: async () => {} }}
          users={users as never}
          access={{ inviteUser: false, inviteRider: false } as never}
          onLinked={() => {}}
        />
      </NextIntlClientProvider>,
    );
    expect(html).toMatch(/<button[^>]*aria-label="Remove access: Ana Cruz"/);
  });
});
