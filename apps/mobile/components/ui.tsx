import type { CheckResult, CheckStatus } from "@pons/client";
import { isAgent, actorLabel, type Actor } from "@pons/client";
import type { ReactNode } from "react";
import { ActivityIndicator, Platform, Pressable, StyleSheet, Text, View, type StyleProp, type ViewStyle } from "react-native";
import { mono, space, useTheme, type Theme } from "../lib/theme";

/**
 * Screen options for one header action on the right. On iOS it's a native bar button item, so
 * it's sized like the back button: a React view in the iOS 26 glass header gets a grey pill
 * around clipped text (#128). `primary` is the filled accent button (the screen's main action);
 * otherwise accent text. Elsewhere it's a HeaderAction.
 */
export function headerAction(t: Theme, label: string, onPress: () => void, opts: { primary?: boolean; a11y?: string } = {}) {
  if (Platform.OS === "ios") {
    return {
      unstable_headerRightItems: () => [
        {
          type: "button" as const,
          label,
          onPress,
          variant: opts.primary ? ("prominent" as const) : ("plain" as const),
          tintColor: t.acc,
          labelStyle: { fontWeight: "600" },
          accessibilityLabel: opts.a11y ?? label,
        },
      ],
    };
  }
  return { headerRight: () => <HeaderAction label={label} onPress={onPress} a11y={opts.a11y} /> };
}

/** A text action in the header. The web header doesn't pad its right edge. */
export function HeaderAction({ label, onPress, a11y }: { label: string; onPress: () => void; a11y?: string }) {
  const t = useTheme();
  return (
    <Pressable onPress={onPress} hitSlop={10} accessibilityLabel={a11y ?? label} style={{ paddingRight: Platform.OS === "web" ? space.lg : 0 }}>
      <Text style={{ color: t.acc, fontSize: 17, fontWeight: "600" }}>{label}</Text>
    </Pressable>
  );
}

export function Label({ children, right }: { children: ReactNode; right?: ReactNode }) {
  const t = useTheme();
  return (
    <View style={s.labelRow}>
      <Text style={[s.label, { color: t.text2 }]}>{children}</Text>
      {right}
    </View>
  );
}

/** A rounded group of rows with hairline separators. */
export function Card({ children, style }: { children: ReactNode; style?: StyleProp<ViewStyle> }) {
  const t = useTheme();
  return <View style={[s.card, { backgroundColor: t.raised, borderColor: t.border }, style]}>{children}</View>;
}

export function Row({ children, onPress, last }: { children: ReactNode; onPress?: () => void; last?: boolean }) {
  const t = useTheme();
  return (
    <Pressable
      onPress={onPress}
      disabled={!onPress}
      style={({ pressed }) => [
        s.row,
        { borderBottomColor: t.border, borderBottomWidth: last ? 0 : StyleSheet.hairlineWidth },
        pressed && { backgroundColor: t.active },
      ]}
    >
      {children}
    </Pressable>
  );
}

export function Chip({ children, accent, mono: isMono }: { children: ReactNode; accent?: boolean; mono?: boolean }) {
  const t = useTheme();
  return (
    <View
      style={[
        s.chip,
        accent ? { backgroundColor: t.accSoft, borderColor: t.accBorder } : { backgroundColor: t.raised, borderColor: t.border },
      ]}
    >
      <Text
        numberOfLines={1}
        style={[s.chipText, { color: accent ? t.accText : t.text2 }, isMono && { fontFamily: mono, fontSize: 11 }]}
      >
        {children}
      </Text>
    </View>
  );
}

export function ActorChip({ actor }: { actor: Actor }) {
  return (
    <Chip accent={isAgent(actor)}>
      {isAgent(actor) ? "agent" : "human"} · {actorLabel(actor)}
    </Chip>
  );
}

export function Button({
  title,
  onPress,
  kind = "default",
  busy,
  disabled,
  style,
}: {
  title: string;
  onPress: () => void;
  /** primary: filled; default/ghost: text-only. */
  kind?: "primary" | "default" | "ghost";
  busy?: boolean;
  disabled?: boolean;
  style?: StyleProp<ViewStyle>;
}) {
  const t = useTheme();
  const off = disabled || busy;
  // Two kinds of button, as on the desktop: filled (the action) and text-only.
  const bg = kind === "primary" ? t.acc : "transparent";
  const fg = kind === "primary" ? t.onAcc : t.accText;
  return (
    <Pressable
      accessibilityRole="button"
      onPress={onPress}
      disabled={off}
      style={({ pressed }) => [
        s.button,
        { backgroundColor: bg, borderColor: "transparent", opacity: off ? 0.45 : pressed ? 0.75 : 1 },
        style,
      ]}
    >
      {busy ? <ActivityIndicator size="small" color={fg} /> : null}
      <Text style={[s.buttonText, { color: fg }]}>{title}</Text>
    </Pressable>
  );
}

/** ✓ pass, ✕ fail, ! error, – not run. */
export function StatusMark({ status }: { status: CheckStatus | "none" }) {
  const t = useTheme();
  const glyph = status === "pass" ? "✓" : status === "fail" ? "✕" : status === "error" ? "!" : "–";
  const solid = status === "pass";
  return (
    <View
      style={[
        s.mark,
        solid ? { backgroundColor: t.acc, borderColor: t.acc } : { borderColor: status === "none" ? t.border : t.borderStrong },
      ]}
    >
      <Text style={{ color: solid ? t.onAcc : status === "none" ? t.text3 : t.text, fontWeight: "700", fontSize: 12 }}>{glyph}</Text>
    </View>
  );
}

export function CheckRow({ check, last }: { check: CheckResult; last?: boolean }) {
  const t = useTheme();
  return (
    <Row last={last}>
      <StatusMark status={check.status} />
      <View style={s.grow}>
        <Text style={[s.rowTitle, { color: t.text }]}>{check.name}</Text>
        <Text style={[s.rowSub, { color: t.text2 }]}>{check.summary}</Text>
      </View>
      <Text style={[s.rowSub, { color: t.text3 }]}>{(check.duration_ms / 1000).toFixed(1)}s</Text>
    </Row>
  );
}

export function Dot({ live }: { live: boolean }) {
  const t = useTheme();
  return <View style={[s.dot, live ? { backgroundColor: t.acc } : { borderWidth: 1.5, borderColor: t.text3 }]} />;
}

export function Banner({ children, onClose }: { children: ReactNode; onClose?: () => void }) {
  const t = useTheme();
  return (
    <Pressable
      onPress={onClose}
      style={[s.banner, { backgroundColor: t.accSoft, borderColor: t.accBorder }]}
    >
      <Text style={[s.bannerText, { color: t.accText }]}>{children}</Text>
    </Pressable>
  );
}

export function ErrorBox({ message }: { message: string }) {
  const t = useTheme();
  return (
    <View style={[s.banner, { backgroundColor: t.raised, borderColor: t.borderStrong }]}>
      <Text style={[s.bannerText, { color: t.text }]}>
        <Text style={{ fontWeight: "700" }}>! </Text>
        {message}
      </Text>
    </View>
  );
}

export function Empty({ children }: { children: ReactNode }) {
  const t = useTheme();
  return <Text style={[s.empty, { color: t.text3 }]}>{children}</Text>;
}

export function Spinner() {
  const t = useTheme();
  return <ActivityIndicator style={{ marginTop: space.xl }} color={t.text3} />;
}

export const s = StyleSheet.create({
  labelRow: { flexDirection: "row", alignItems: "center", justifyContent: "space-between", marginTop: space.xl, marginBottom: space.sm },
  label: { fontSize: 13, fontWeight: "600", letterSpacing: 0.3, textTransform: "uppercase" },
  card: { borderRadius: 12, borderWidth: StyleSheet.hairlineWidth, overflow: "hidden" },
  row: { flexDirection: "row", alignItems: "center", gap: space.md, paddingHorizontal: space.lg, paddingVertical: space.md, minHeight: 48 },
  grow: { flex: 1, gap: 2 },
  rowTitle: { fontSize: 16, fontWeight: "500" },
  rowSub: { fontSize: 13 },
  chip: { borderRadius: 999, borderWidth: StyleSheet.hairlineWidth, paddingHorizontal: 10, paddingVertical: 3, maxWidth: "100%" },
  chipText: { fontSize: 12, fontWeight: "500" },
  button: { flexDirection: "row", alignItems: "center", justifyContent: "center", gap: space.sm, minHeight: 46, paddingHorizontal: space.lg, borderRadius: 10, borderWidth: StyleSheet.hairlineWidth },
  buttonText: { fontSize: 16, fontWeight: "600" },
  mark: { width: 22, height: 22, borderRadius: 11, borderWidth: 1.5, alignItems: "center", justifyContent: "center" },
  dot: { width: 10, height: 10, borderRadius: 5 },
  banner: { borderRadius: 10, borderWidth: StyleSheet.hairlineWidth, padding: space.md, marginTop: space.md },
  bannerText: { fontSize: 14, lineHeight: 20 },
  empty: { fontSize: 14, textAlign: "center", padding: space.xl },
});
