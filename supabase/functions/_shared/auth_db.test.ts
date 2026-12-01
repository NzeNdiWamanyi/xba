import {
  assertEquals,
  assertRejects,
} from "https://deno.land/std@0.224.0/assert/mod.ts";
import {
  clientIpFromHeaders,
  isAllowed,
  isExpired,
  parseStartPayload,
  randomDeviceToken,
  RateLimitError,
  sha256Hex,
} from "./auth_db.ts";

Deno.test("sha256Hex produces stable 64-character lowercase hex", async () => {
  const hex = await sha256Hex("hello");
  assertEquals(hex.length, 64);
  assertEquals(hex, await sha256Hex("hello"));
  assertEquals(/^[0-9a-f]{64}$/.test(hex), true);
});

Deno.test("isExpired distinguishes past and future timestamps", () => {
  const now = new Date("2026-01-01T00:00:00Z");
  assertEquals(isExpired({ expires_at: "2025-12-31T23:59:59Z" }, now), true);
  assertEquals(isExpired({ expires_at: "2026-01-01T00:00:01Z" }, now), false);
});

Deno.test("parseStartPayload extracts only a start deep-link payload", () => {
  const requestId = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
  assertEquals(parseStartPayload(`/start ${requestId}`), requestId);
  assertEquals(parseStartPayload("/start"), null);
  assertEquals(parseStartPayload("/start "), null);
  assertEquals(parseStartPayload("hello there"), null);
  assertEquals(parseStartPayload(undefined), null);
});

Deno.test("randomDeviceToken returns 32 random bytes as lowercase hex", () => {
  const token = randomDeviceToken();
  assertEquals(token.length, 64);
  assertEquals(/^[0-9a-f]{64}$/.test(token), true);
});

Deno.test("clientIpFromHeaders trusts the platform client IP header", () => {
  assertEquals(
    clientIpFromHeaders(
      new Headers({
        "cf-connecting-ip": "203.0.113.8",
        "x-forwarded-for": "spoofed",
      }),
    ),
    "203.0.113.8",
  );
  assertEquals(
    clientIpFromHeaders(new Headers({ "x-forwarded-for": "spoofed" })),
    "unknown",
  );
});

Deno.test("isAllowed denies Telegram users absent from the allowlist", async () => {
  const client = {
    from: (table: string) => {
      assertEquals(table, "allowed_users");
      return {
        select: () => ({
          eq: () => ({
            maybeSingle: async () => ({ data: null, error: null }),
          }),
        }),
      };
    },
  } as unknown as Parameters<typeof isAllowed>[0];
  assertEquals(await isAllowed(client, 12345), false);
});

Deno.test("RateLimitError is importable and throwable", async () => {
  await assertRejects(
    () => Promise.reject(new RateLimitError()),
    RateLimitError,
  );
});
