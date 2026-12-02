import { parseDiff } from "@pons/client";
import { useMemo, useState } from "react";
import { Pressable, ScrollView, StyleSheet, Text, View } from "react-native";
import { mono, space, useTheme } from "../lib/theme";

/** A unified diff, one collapsible section per file. Additions are blue-tinted; deletions gray. */
export function DiffView({ diff, truncated }: { diff: string; truncated?: boolean }) {
  const t = useTheme();
  const files = useMemo(() => parseDiff(diff), [diff]);
  const [open, setOpen] = useState<Record<string, boolean>>({});
  if (files.length === 0) return <Text style={{ color: t.text3, fontSize: 14 }}>No changes yet.</Text>;

  return (
    <View style={{ gap: space.md }}>
      {files.map((f, i) => {
        const expanded = open[f.path] ?? i === 0;
        return (
          <View key={f.path} style={[s.file, { borderColor: t.border, backgroundColor: t.side }]}>
            <Pressable onPress={() => setOpen({ ...open, [f.path]: !expanded })} style={[s.head, { backgroundColor: t.raised }]}>
              <Text style={{ color: t.text2, fontSize: 12 }}>{expanded ? "▾" : "▸"}</Text>
              <Text numberOfLines={1} ellipsizeMode="head" style={[s.path, { color: t.text }]}>
                {f.path}
              </Text>
              <Text style={[s.count, { color: t.accText }]}>+{f.added}</Text>
              <Text style={[s.count, { color: t.text2 }]}>−{f.deleted}</Text>
            </Pressable>
            {expanded && (
              <ScrollView horizontal showsHorizontalScrollIndicator={false}>
                <View style={{ minWidth: "100%" }}>
                  {f.lines.map((l, j) => (
                    <Text
                      key={j}
                      style={[
                        s.line,
                        { color: l.kind === "hunk" ? t.accText : l.kind === "del" ? t.text2 : t.text },
                        l.kind === "add" && { backgroundColor: t.accSoft },
                        l.kind === "del" && { backgroundColor: t.active },
                        l.kind === "hunk" && { backgroundColor: t.raised },
                      ]}
                    >
                      {l.text || " "}
                    </Text>
                  ))}
                </View>
              </ScrollView>
            )}
          </View>
        );
      })}
      {truncated && <Text style={{ color: t.text3, fontSize: 13 }}>The diff was cut short. Open it on desktop for the rest.</Text>}
    </View>
  );
}

const s = StyleSheet.create({
  file: { borderRadius: 10, borderWidth: StyleSheet.hairlineWidth, overflow: "hidden" },
  head: { flexDirection: "row", alignItems: "center", gap: space.sm, paddingHorizontal: space.md, paddingVertical: 10 },
  path: { flex: 1, fontFamily: mono, fontSize: 12 },
  count: { fontFamily: mono, fontSize: 12, fontWeight: "600" },
  line: { fontFamily: mono, fontSize: 12, lineHeight: 18, paddingHorizontal: space.md },
});
