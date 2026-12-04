// The sections of the Settings page (#124), in page order. The sidebar's
// Settings menu and the page's own table of contents both list these, and each
// card renders itself inside a <SettingsSection> with the matching id.

import type { ReactNode } from "react";

export const SETTINGS_SECTIONS = [
  { id: "general", title: "General" },
  { id: "agents", title: "Agents" },
  { id: "git-accounts", title: "Git accounts" },
  { id: "github-app", title: "GitHub App" },
  { id: "cloud-host", title: "Cloud host" },
  { id: "machines", title: "Machines" },
  { id: "notifications", title: "Notifications" },
  { id: "remote-access", title: "Remote access" },
  { id: "pair-phone", title: "Pair a phone" },
  { id: "paired-devices", title: "Paired devices" },
  { id: "updates", title: "Updates" },
  { id: "cli-tools", title: "Command line tools" },
] as const;

export type SettingsSectionId = (typeof SETTINGS_SECTIONS)[number]["id"];

export const sectionTitle = (id: SettingsSectionId) => SETTINGS_SECTIONS.find((s) => s.id === id)!.title;

export const sectionElementId = (id: SettingsSectionId) => `settings-${id}`;

/** A section of the Settings page: a large title (with the section's buttons on its right) above a card. */
export function SettingsSection({ id, actions, children }: { id: SettingsSectionId; actions?: ReactNode; children: ReactNode }) {
  return (
    <section className="settings-section" id={sectionElementId(id)} data-section={id}>
      <div className="settings-section-head">
        <h2>{sectionTitle(id)}</h2>
        <span className="spacer" />
        {actions}
      </div>
      <div className="card settings-card">{children}</div>
    </section>
  );
}
