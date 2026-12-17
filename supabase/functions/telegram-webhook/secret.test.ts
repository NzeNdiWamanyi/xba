import { assertEquals } from "https://deno.land/std@0.224.0/assert/mod.ts";
import { hasValidWebhookSecret } from "./secret.ts";

const requestHeaders = (value?: string): Headers =>
  value === undefined
    ? new Headers()
    : new Headers({ "x-telegram-bot-api-secret-token": value });

Deno.test("correct Telegram webhook secret is accepted", () => {
  Deno.env.set("TELEGRAM_WEBHOOK_SECRET", "shared-secret");
  assertEquals(hasValidWebhookSecret(requestHeaders("shared-secret")), true);
});

Deno.test("missing or incorrect Telegram webhook secret is rejected", () => {
  Deno.env.set("TELEGRAM_WEBHOOK_SECRET", "shared-secret");
  assertEquals(hasValidWebhookSecret(requestHeaders()), false);
  assertEquals(hasValidWebhookSecret(requestHeaders("forged")), false);
});

Deno.test("missing secret configuration rejects every call", () => {
  Deno.env.delete("TELEGRAM_WEBHOOK_SECRET");
  assertEquals(hasValidWebhookSecret(requestHeaders("anything")), false);
});
