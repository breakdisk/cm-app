import { Package, MapPin, Clock, CheckCircle2, XCircle, AlertCircle, Truck } from "lucide-react";

interface StatusStyle { label: string; color: string; icon: React.ElementType }

const STATUS_CONFIG: Record<string, StatusStyle> = {
  pending:            { label: "Pending",            color: "#FFAB00", icon: Clock },
  confirmed:          { label: "Confirmed",          color: "#00E5FF", icon: CheckCircle2 },
  assigned_to_driver: { label: "Driver Assigned",    color: "#00E5FF", icon: CheckCircle2 },
  out_for_pickup:     { label: "Driver On The Way",  color: "#00E5FF", icon: Truck },
  picked_up:          { label: "Picked Up",          color: "#00E5FF", icon: Package },
  in_transit:         { label: "In Transit",         color: "#A855F7", icon: Truck },
  at_hub:             { label: "At Hub",             color: "#A855F7", icon: MapPin },
  out_for_delivery:   { label: "Out for Delivery",   color: "#00FF88", icon: Truck },
  delivery_attempted: { label: "Delivery Attempted", color: "#FFAB00", icon: AlertCircle },
  delivered:          { label: "Delivered",          color: "#00FF88", icon: CheckCircle2 },
  delivery_failed:    { label: "Delivery Failed",    color: "#FF3B5C", icon: XCircle },
  failed:             { label: "Delivery Failed",    color: "#FF3B5C", icon: XCircle },
  cancelled:          { label: "Cancelled",          color: "#6B7280", icon: XCircle },
  return_initiated:   { label: "Return Initiated",   color: "#FFAB00", icon: AlertCircle },
  returned:           { label: "Returned",           color: "#FFAB00", icon: AlertCircle },
};

const words = (status: string): string =>
  status.split("_").map((w) => w.charAt(0).toUpperCase() + w.slice(1)).join(" ");

export function getStatus(key: string): StatusStyle {
  if (Object.prototype.hasOwnProperty.call(STATUS_CONFIG, key)) return STATUS_CONFIG[key];
  return { label: words(key), color: "#00E5FF", icon: Package };
}
