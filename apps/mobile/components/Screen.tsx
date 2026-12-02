import { useState, type ReactNode } from "react";
import { RefreshControl, ScrollView, StyleSheet, View, type StyleProp, type ViewStyle } from "react-native";
import { useSafeAreaInsets } from "react-native-safe-area-context";
import { space, useTheme } from "../lib/theme";

/**
 * A scrolling page with a 16pt gutter that respects the bottom safe area (and
 * an optional pinned footer). Headers come from the navigator, which already
 * handles the top inset.
 */
export function Screen({
  children,
  footer,
  onRefresh,
  contentStyle,
}: {
  children: ReactNode;
  footer?: ReactNode;
  onRefresh?: () => Promise<void>;
  contentStyle?: StyleProp<ViewStyle>;
}) {
  const t = useTheme();
  const insets = useSafeAreaInsets();
  return (
    <View style={[s.fill, { backgroundColor: t.bg }]}>
      <ScrollView
        contentInsetAdjustmentBehavior="automatic"
        keyboardShouldPersistTaps="handled"
        refreshControl={onRefresh ? <Refresh onRefresh={onRefresh} /> : undefined}
        contentContainerStyle={[
          { paddingHorizontal: space.lg, paddingTop: space.md, paddingBottom: (footer ? space.lg : insets.bottom) + space.xl },
          contentStyle,
        ]}
      >
        {children}
      </ScrollView>
      {footer ? (
        <View style={[s.footer, { backgroundColor: t.bg, borderTopColor: t.border, paddingBottom: Math.max(insets.bottom, space.md) }]}>
          {footer}
        </View>
      ) : null}
    </View>
  );
}

function Refresh({ onRefresh }: { onRefresh: () => Promise<void> }) {
  const [on, setOn] = useState(false);
  return (
    <RefreshControl
      refreshing={on}
      onRefresh={() => {
        setOn(true);
        void onRefresh().finally(() => setOn(false));
      }}
    />
  );
}

const s = StyleSheet.create({
  fill: { flex: 1 },
  footer: { flexDirection: "row", gap: space.md, paddingHorizontal: space.lg, paddingTop: space.md, borderTopWidth: StyleSheet.hairlineWidth },
});
