// Just enough Markdown for chat replies: paragraphs, bullet and numbered
// lists, headings, fenced code, `inline code` and **bold**. Everything else
// shows as text.
import { Fragment, type ReactNode } from "react";
import { ScrollView, StyleSheet, Text, View } from "react-native";
import { mono, space, useTheme, type Theme } from "../lib/theme";

function inline(text: string, t: Theme, key: string): ReactNode[] {
  const out: ReactNode[] = [];
  const re = /(`[^`]+`|\*\*[^*]+\*\*)/g;
  let last = 0;
  let m: RegExpExecArray | null;
  let i = 0;
  while ((m = re.exec(text))) {
    if (m.index > last) out.push(text.slice(last, m.index));
    const tok = m[0];
    if (tok.startsWith("`")) {
      out.push(
        <Text key={`${key}-${i++}`} style={{ fontFamily: mono, fontSize: 13, backgroundColor: t.raised, color: t.text }}>
          {tok.slice(1, -1)}
        </Text>,
      );
    } else {
      out.push(
        <Text key={`${key}-${i++}`} style={{ fontWeight: "700" }}>
          {tok.slice(2, -2)}
        </Text>,
      );
    }
    last = m.index + tok.length;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}

export function Markdown({ text, color }: { text: string; color?: string }) {
  const t = useTheme();
  const fg = color ?? t.text;
  const blocks: ReactNode[] = [];
  const lines = text.replace(/\r\n/g, "\n").split("\n");
  let para: string[] = [];
  let k = 0;
  const flush = () => {
    if (para.length) {
      blocks.push(
        <Text key={k++} selectable style={[s.p, { color: fg }]}>
          {inline(para.join(" "), t, `p${k}`)}
        </Text>,
      );
      para = [];
    }
  };
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (line.startsWith("```")) {
      flush();
      const code: string[] = [];
      i++;
      while (i < lines.length && !lines[i].startsWith("```")) code.push(lines[i++]);
      blocks.push(
        <ScrollView key={k++} horizontal style={[s.code, { backgroundColor: t.raised, borderColor: t.border }]}>
          <Text selectable style={{ fontFamily: mono, fontSize: 12, lineHeight: 18, color: t.text }}>
            {code.join("\n")}
          </Text>
        </ScrollView>,
      );
      continue;
    }
    const bullet = /^\s*([-*•]|\d+[.)])\s+(.*)$/.exec(line);
    const heading = /^#{1,4}\s+(.*)$/.exec(line);
    if (bullet) {
      flush();
      const marker = /\d/.test(bullet[1]) ? bullet[1] : "•";
      blocks.push(
        <View key={k++} style={s.li}>
          <Text style={[s.p, { color: t.text3, width: marker.length > 1 ? 22 : 14 }]}>{marker}</Text>
          <Text selectable style={[s.p, { color: fg, flex: 1 }]}>
            {inline(bullet[2], t, `l${k}`)}
          </Text>
        </View>,
      );
    } else if (heading) {
      flush();
      blocks.push(
        <Text key={k++} selectable style={[s.p, { color: fg, fontWeight: "700" }]}>
          {inline(heading[1], t, `h${k}`)}
        </Text>,
      );
    } else if (line.trim() === "") {
      flush();
    } else {
      para.push(line.trim());
    }
  }
  flush();
  return <View style={s.wrap}>{blocks.map((b, i) => <Fragment key={i}>{b}</Fragment>)}</View>;
}

const s = StyleSheet.create({
  wrap: { gap: space.sm },
  p: { fontSize: 15, lineHeight: 22 },
  li: { flexDirection: "row", gap: 4, paddingLeft: 2 },
  code: { borderRadius: 8, borderWidth: StyleSheet.hairlineWidth, padding: space.sm },
});
