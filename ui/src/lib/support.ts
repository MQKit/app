// "Export logs" and "Save details for support": the user picks where the ZIP goes
// (to attach it to an e-mail), then its folder opens with it selected.
import { api } from "./api";

/** The saved file's name, or null when the user closed the dialog. Throws when writing fails. */
export async function saveLogs(): Promise<string | null> {
  const { save } = await import("@tauri-apps/plugin-dialog");
  const chosen = await save({ defaultPath: await api.logsSuggestedPath(), filters: [{ name: "ZIP", extensions: ["zip"] }] });
  if (!chosen) return null;
  const path = await api.exportLogs(chosen);
  await api.reveal(path);
  return path.split(/[\\/]/).pop() ?? path;
}
