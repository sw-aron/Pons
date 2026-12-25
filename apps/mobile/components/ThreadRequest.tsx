import type { ChatThreads, ThreadApproval } from "@pons/client";
import { useState } from "react";
import { Text, View } from "react-native";
import { useAction } from "../lib/hooks";
import { space, useTheme } from "../lib/theme";
import { ApprovalCard } from "./Chat";
import { Button, ErrorBox } from "./ui";

/** Mount by receipt. Only the originating chat can reveal tool arguments. */
export function ThreadRequest({ api, card, reload, inChat = false }: {
  api: ChatThreads;
  card: ThreadApproval;
  reload: () => Promise<void>;
  inChat?: boolean;
}) {
  const t = useTheme();
  const action = useAction();
  const [review, setReview] = useState<{ shown: ThreadApproval; text: string }>();
  const question = card.category === "question";
  if (question && card.can_allow) {
    return <ApprovalCard approval={card} canAnswer onAnswer={async () => {}}
      onReply={async answers => {
        await api.answer(card, answers !== null, answers ?? undefined);
        await reload();
      }} />;
  }
  const decide = (allow: boolean) => action.run("answer", async () => {
    await api.answer(allow && review ? review.shown : card, allow);
    await reload();
  });
  return <View style={{ backgroundColor: t.accSoft, borderRadius: 14, padding: space.md, gap: space.sm }}>
    <Text style={{ color: t.text, fontWeight: "600" }}>{card.tool}</Text>
    <Text selectable style={{ color: t.text2 }}>{card.summary}</Text>
    {!card.can_allow && <Text style={{ color: t.text2 }}>Only dismissal is available for this request.</Text>}
    {card.can_allow && !inChat && <Text style={{ color: t.text2 }}>Open chat to review and allow this action.</Text>}
    {inChat && card.can_allow && (review ? <>
      <Text selectable style={{ color: t.text }}>{review.text}</Text>
      <Button title="Allow once" kind="primary" disabled={!!action.busy} onPress={() => void decide(true)} />
    </> : <Button title="Review action" disabled={!!action.busy} onPress={() => void action.run("review", async () => {
      const input = await api.review(card);
      if (input === undefined) throw new Error("Action details unavailable");
      setReview({ shown: card, text: JSON.stringify(input, null, 2) });
    })} />)}
    <Button title={question ? "Dismiss" : "Deny"} disabled={!!action.busy} onPress={() => void decide(false)} />
    {action.error && <ErrorBox message={action.error} />}
  </View>;
}
