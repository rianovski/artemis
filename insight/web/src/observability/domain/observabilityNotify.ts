/** Why a Teams chat id cannot be saved, or "" when it can (empty removes the route). */
export function notifyChatProblem(text: string): string {
  const chat = text.trim();
  if (/\s/.test(chat)) return "A chat id has no spaces.";
  if (chat.length > 512) return "A chat id is at most 512 characters.";
  return "";
}
