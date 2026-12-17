import {
  deleteRequest,
  getRequest,
  isAllowed,
  isExpired,
  parseStartPayload,
  serviceClient,
  setRequestOutcome,
} from "../_shared/auth_db.ts";
import { corsHeaders } from "../_shared/cors.ts";
import {
  approvalDecision,
  EXPIRED_MESSAGE,
  HANDLED_MESSAGE,
  LOGIN_PROMPT,
} from "./messages.ts";
import { hasValidWebhookSecret } from "./secret.ts";

const BOT_API = "https://api.telegram.org";

interface TelegramUser {
  id: number;
  username?: string;
}

interface TelegramUpdate {
  message?: {
    text?: string;
    chat: { id: number };
    from?: TelegramUser;
  };
}

function reply(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { ...corsHeaders, "Content-Type": "application/json" },
  });
}

async function sendMessage(chatId: number, text: string): Promise<void> {
  const token = Deno.env.get("TELEGRAM_BOT_TOKEN");
  if (!token) throw new Error("Telegram bot is not configured");
  const response = await fetch(`${BOT_API}/bot${token}/sendMessage`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ chat_id: chatId, text }),
  });
  if (!response.ok) console.error("telegram sendMessage failed");
}

Deno.serve(async (request) => {
  if (request.method === "OPTIONS") {
    return new Response("ok", { headers: corsHeaders });
  }
  if (!hasValidWebhookSecret(request.headers)) {
    return reply(401, { detail: "unauthorized webhook call" });
  }

  let update: TelegramUpdate;
  try {
    update = await request.json();
  } catch {
    return reply(400, { detail: "invalid JSON body" });
  }

  const message = update.message;
  const user = message?.from;
  if (!message || !user) return reply(200, { ok: true });
  const requestId = parseStartPayload(message.text);
  if (!requestId) {
    await sendMessage(message.chat.id, LOGIN_PROMPT);
    return reply(200, { ok: true });
  }

  try {
    const client = serviceClient();
    const loginRequest = await getRequest(client, requestId);
    if (!loginRequest || isExpired(loginRequest)) {
      if (loginRequest) await deleteRequest(client, requestId);
      await sendMessage(message.chat.id, EXPIRED_MESSAGE);
      return reply(200, { ok: true });
    }
    if (loginRequest.status !== "pending") {
      await sendMessage(message.chat.id, HANDLED_MESSAGE);
      return reply(200, { ok: true });
    }

    const decision = approvalDecision(await isAllowed(client, user.id));
    const updated = await setRequestOutcome(
      client,
      requestId,
      decision.status,
      user.id,
      user.username ?? "",
    );
    if (!updated) {
      await sendMessage(message.chat.id, HANDLED_MESSAGE);
      return reply(200, { ok: true });
    }
    await sendMessage(message.chat.id, decision.message);
    return reply(200, { ok: true });
  } catch {
    console.error("telegram-webhook failed");
    return reply(500, { detail: "login service error" });
  }
});
