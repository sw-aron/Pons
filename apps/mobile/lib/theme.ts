// Two colors: a neutral gray and one blue accent, in shades. Same tokens as
// apps/desktop/src/styles.css. Pass/fail/conflict are told apart by symbols
// and weight, never by hue.
import { Platform, useColorScheme } from "react-native";

export interface Theme {
  dark: boolean;
  bg: string;
  side: string;
  raised: string;
  active: string;
  border: string;
  borderStrong: string;
  text: string;
  text2: string;
  text3: string;
  acc: string;
  accText: string;
  accSoft: string;
  accBorder: string;
  onAcc: string;
}

export const light: Theme = {
  dark: false,
  bg: "#ffffff",
  side: "#fafafa",
  raised: "#f4f4f5",
  active: "#e9e9eb",
  border: "#e4e4e7",
  borderStrong: "#d4d4d8",
  text: "#18181b",
  text2: "#52525b",
  text3: "#a1a1aa",
  acc: "#2563eb",
  accText: "#1d4ed8",
  accSoft: "#eff4ff",
  accBorder: "#bfd3fe",
  onAcc: "#ffffff",
};

export const dark: Theme = {
  dark: true,
  bg: "#0c0c0d",
  side: "#111113",
  raised: "#18181b",
  active: "#232327",
  border: "#232327",
  borderStrong: "#2e2e33",
  text: "#ececee",
  text2: "#a1a1aa",
  text3: "#63636b",
  acc: "#3b82f6",
  accText: "#93b8fb",
  accSoft: "#14213b",
  accBorder: "#1e3a6b",
  onAcc: "#ffffff",
};

export function useTheme(): Theme {
  return useColorScheme() === "dark" ? dark : light;
}

export const mono = Platform.select({ ios: "Menlo", default: "monospace" });
export const space = { xs: 4, sm: 8, md: 12, lg: 16, xl: 24 };
