/** Missing configuration or a mismatched request secret fails closed. */
export function hasValidWebhookSecret(headers: Headers): boolean {
  const expected = Deno.env.get("TELEGRAM_WEBHOOK_SECRET");
  const actual = headers.get("x-telegram-bot-api-secret-token");
  return Boolean(expected && actual && expected === actual);
}
