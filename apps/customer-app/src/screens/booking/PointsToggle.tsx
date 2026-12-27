/** "Use Loyalty Points", where points can pay part of the price. */
import React from "react";
import { StyleSheet, Switch, Text, View } from "react-native";
import { B } from "./bookingTheme";
import { money } from "../../services/api/price";
import { pointValue, type MyPoints } from "../../services/api/points";

export function PointsToggle({ points, currency, value, onChange }: {
  points: MyPoints;
  currency: string;
  value: boolean;
  onChange: (value: boolean) => void;
}) {
  return (
    <View style={s.loyaltyRedeemRow}>
      <View style={{ flex: 1 }}>
        <Text style={s.loyaltyRedeemTitle}>
          Use {points.balance} points · up to {money(points.balance * pointValue(points, currency), currency)} off
        </Text>
        <Text style={s.loyaltyRedeemSub}>At most half of the price</Text>
      </View>
      <Switch value={value} onValueChange={onChange}
        accessibilityLabel="Use loyalty points"
        thumbColor={value ? B.local : "rgba(255,255,255,0.3)"}
        trackColor={{ false: B.border, true: B.localA(0.3) }} />
    </View>
  );
}

const s = StyleSheet.create({
  loyaltyRedeemRow:  { flexDirection: "row", alignItems: "center", backgroundColor: B.localA(0.04), borderWidth: 1, borderColor: B.localA(0.15), borderRadius: 10, padding: 12, gap: 12 },
  loyaltyRedeemTitle:{ fontSize: 13, fontWeight: "600", color: B.ink },
  loyaltyRedeemSub:  { fontSize: 11, color: "rgba(255,255,255,0.35)", marginTop: 2 },
});
