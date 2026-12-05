import { Text, View } from "react-native";

import type { KitchenStatus, KitchenView } from "@/api/tracking";
import { theme } from "@/theme";
import { kitchenLine } from "./kitchen";

const DOT: Record<KitchenStatus, string> = {
  waiting: theme.amber,
  preparing: theme.cyan,
  ready: theme.green,
  collected: theme.green,
  served: theme.green,
  refused: theme.red,
  problem: theme.red,
};

const fmtTime = (iso: string) =>
  new Date(iso).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });

/** One row per restaurant, so a multi-stall order shows which kitchen is the slow one. */
export function KitchenSection({ kitchen }: { kitchen: KitchenView[] }) {
  return (
    <View style={{ gap: 10 }}>
      <Text style={{ color: theme.faint, fontSize: 12, fontWeight: "700", letterSpacing: 0.5 }}>
        Kitchen
      </Text>
      {kitchen.map((k, i) => (
        <View key={i} style={{ flexDirection: "row", gap: 10 }}>
          <View
            style={{
              width: 8,
              height: 8,
              borderRadius: 4,
              backgroundColor: DOT[k.status],
              marginTop: 5,
            }}
          />
          <Text style={{ flex: 1, color: theme.text, fontSize: 14, lineHeight: 19 }}>
            {kitchenLine(k, fmtTime)}
          </Text>
        </View>
      ))}
    </View>
  );
}
