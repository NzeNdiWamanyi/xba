export type AuthConfig = { supabase_url: string; anon_key: string };
export type LoginStart = { request_id: string; deep_link: string };
export type LoginPoll = {
  status: "pending" | "approved" | "denied" | "expired";
  device_token?: string;
  telegram_username?: string;
};
export type CurrentUser = { telegram_username: string };

export const LOGIN_POLL_INTERVAL_MS = 2_000;
export const LOGIN_POLL_ATTEMPTS = 30;

async function readJson<T>(response: Response): Promise<T> {
  if (!response.ok) throw new Error(`Request failed (${response.status})`);
  return response.json() as Promise<T>;
}

export async function getAuthConfig(): Promise<AuthConfig> {
  return readJson(await fetch("/api/auth/config", { credentials: "same-origin" }));
}

export async function startLogin(config: AuthConfig): Promise<LoginStart> {
  return readJson(await fetch(`${config.supabase_url}/functions/v1/login-start`, {
    method: "POST",
    headers: { apikey: config.anon_key, "Content-Type": "application/json" },
    body: "{}",
  }));
}

export async function pollLogin(config: AuthConfig, requestId: string): Promise<LoginPoll> {
  const response = await fetch(`${config.supabase_url}/functions/v1/login-poll`, {
    method: "POST",
    headers: { apikey: config.anon_key, "Content-Type": "application/json" },
    body: JSON.stringify({ request_id: requestId }),
  });
  // login-poll answers an expired or already-claimed request with 410 and a
  // `{status:"expired"}` body; surface that as a poll outcome instead of
  // letting `readJson` turn it into a generic failure.
  if (response.status === 410) return { status: "expired" };
  return readJson(response);
}

export async function createSession(deviceToken: string): Promise<void> {
  await readJson(await fetch("/auth/session", {
    method: "POST", credentials: "same-origin",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ device_token: deviceToken }),
  }));
}

export async function fetchMe(): Promise<CurrentUser | null> {
  const response = await fetch("/api/me", { credentials: "same-origin" });
  if (response.status === 401) return null;
  return readJson(response);
}

export function csrfHeader(): Record<string, string> {
  const entry = document.cookie.split(";").map((value) => value.trim())
    .find((value) => value.startsWith("xba_csrf="));
  return entry ? { "x-csrf-token": decodeURIComponent(entry.slice("xba_csrf=".length)) } : {};
}

export async function logout(): Promise<void> {
  const response = await fetch("/auth/session", {
    method: "DELETE", credentials: "same-origin", headers: csrfHeader(),
  });
  if (!response.ok) throw new Error(`Logout failed (${response.status})`);
}
