"use client";
import { cardSalesApi } from "@/lib/api/card-sales";
import { CardSales } from "./CardSales";

export function MyCardSales() {
  return <CardSales load={cardSalesApi.mine} />;
}
