import { createClient, type SupabaseClient } from "npm:@supabase/supabase-js@2";

export interface LoginRequestRow {
  request_id: string;
  ip_hash: string;
  telegram_user_id: number | null;
  telegram_username: string;
  status: "pending" | "approved" | "denied";
  expires_at: string;
}

export const LOGIN_TTL_MINUTES = 10;
export const MAX_PENDING_PER_IP = 5;

export function serviceClient(): SupabaseClient {
  const url = Deno.env.get("SUPABASE_URL");
  const key = Deno.env.get("SUPABASE_SERVICE_ROLE_KEY");
  if (!url || !key) throw new Error("Supabase runtime environment missing");
  return createClient(url, key, { auth: { persistSession: false } });
}

export function botUsername(): string {
  return Deno.env.get("TELEGRAM_BOT_USERNAME") ?? "";
}

/**
 * Resolves the caller's address for the per-IP pending-login cap.
 *
 * Supabase's hosted edge gateway may present the client address as
 * `cf-connecting-ip` (Cloudflare) or `x-real-ip` (API gateway); a Supabase
 * maintainer has also documented that `x-forwarded-for` carries the client
 * address. Prefer the platform-set headers and only then the left-most
 * `x-forwarded-for` hop.
 *
 * Returns `null` when no address is present so `login-start` can fail closed
 * instead of collapsing every request into one shared rate-limit bucket.
 */
export function clientIpFromHeaders(headers: Headers): string | null {
  for (const header of ["cf-connecting-ip", "x-real-ip"]) {
    const value = headers.get(header)?.trim();
    if (value) return value;
  }
  const forwarded = headers.get("x-forwarded-for");
  const firstHop = forwarded?.split(",")[0]?.trim();
  return firstHop || null;
}

export async function sha256Hex(input: string): Promise<string> {
  const digest = await crypto.subtle.digest(
    "SHA-256",
    new TextEncoder().encode(input),
  );
  return [...new Uint8Array(digest)].map((byte) =>
    byte.toString(16).padStart(2, "0")
  ).join("");
}

export function isExpired(
  row: { expires_at: string },
  now: Date = new Date(),
): boolean {
  return new Date(row.expires_at).getTime() <= now.getTime();
}

export function parseStartPayload(text: string | undefined): string | null {
  if (!text) return null;
  const match = /^\/start(?:\s+([^\s]+))?$/.exec(text.trim());
  return match?.[1] ?? null;
}

export function randomDeviceToken(): string {
  const bytes = new Uint8Array(32);
  crypto.getRandomValues(bytes);
  return [...bytes].map((byte) => byte.toString(16).padStart(2, "0")).join("");
}

export async function createLoginRequest(
  client: SupabaseClient,
  ipHash: string,
): Promise<string> {
  const { count, error } = await client
    .from("login_requests")
    .select("request_id", { count: "exact", head: true })
    .eq("ip_hash", ipHash)
    .eq("status", "pending")
    .gt("expires_at", new Date().toISOString());
  if (error) throw new Error(`rate check failed: ${error.message}`);
  if ((count ?? 0) >= MAX_PENDING_PER_IP) throw new RateLimitError();

  const { data, error: insertError } = await client
    .from("login_requests")
    .insert({ ip_hash: ipHash })
    .select("request_id")
    .single();
  if (insertError || !data) {
    throw new Error(`login request insert failed: ${insertError?.message}`);
  }
  return data.request_id as string;
}

export class RateLimitError extends Error {
  constructor() {
    super("too many pending login requests");
  }
}

export async function getRequest(
  client: SupabaseClient,
  requestId: string,
): Promise<LoginRequestRow | null> {
  if (
    !/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(
      requestId,
    )
  ) {
    return null;
  }
  const { data, error } = await client
    .from("login_requests")
    .select("*")
    .eq("request_id", requestId)
    .maybeSingle();
  if (error) throw new Error(`login request lookup failed: ${error.message}`);
  return (data as LoginRequestRow | null) ?? null;
}

export async function setRequestOutcome(
  client: SupabaseClient,
  requestId: string,
  status: "approved" | "denied",
  telegramUserId: number,
  telegramUsername: string,
): Promise<boolean> {
  const { data, error } = await client
    .from("login_requests")
    .update({
      status,
      telegram_user_id: telegramUserId,
      telegram_username: telegramUsername,
    })
    .eq("request_id", requestId)
    .eq("status", "pending")
    .select("request_id")
    .maybeSingle();
  if (error) throw new Error(`login request update failed: ${error.message}`);
  return data !== null;
}

export async function deleteRequest(
  client: SupabaseClient,
  requestId: string,
): Promise<void> {
  const { error } = await client.from("login_requests").delete().eq(
    "request_id",
    requestId,
  );
  if (error) throw new Error(`login request delete failed: ${error.message}`);
}

export async function isAllowed(
  client: SupabaseClient,
  telegramUserId: number,
): Promise<boolean> {
  const { data, error } = await client
    .from("allowed_users")
    .select("telegram_user_id")
    .eq("telegram_user_id", telegramUserId)
    .maybeSingle();
  if (error) throw new Error(`allowlist lookup failed: ${error.message}`);
  return data !== null;
}

/** Claims an approved login request and mints one device token for its poller. */
export async function issueDevice(
  client: SupabaseClient,
  requestId: string,
  telegramUserId: number,
  telegramUsername: string,
): Promise<string | null> {
  const { data: claimed, error: claimError } = await client
    .from("login_requests")
    .delete()
    .eq("request_id", requestId)
    .eq("status", "approved")
    .select("request_id")
    .maybeSingle();
  if (claimError) {
    throw new Error(`login request claim failed: ${claimError.message}`);
  }
  if (!claimed) return null;

  const token = randomDeviceToken();
  const { error } = await client.from("devices").insert({
    device_token_hash: await sha256Hex(token),
    telegram_user_id: telegramUserId,
    telegram_username: telegramUsername,
  });
  if (error) throw new Error(`device insert failed: ${error.message}`);
  return token;
}
