import {
  botUsername,
  clientIpFromHeaders,
  createLoginRequest,
  RateLimitError,
  serviceClient,
  sha256Hex,
} from "../_shared/auth_db.ts";
import { corsHeaders } from "../_shared/cors.ts";

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { ...corsHeaders, "Content-Type": "application/json" },
  });
}

Deno.serve(async (request) => {
  if (request.method === "OPTIONS") {
    return new Response("ok", { headers: corsHeaders });
  }
  if (request.method !== "POST") {
    return json(405, { detail: "method not allowed" });
  }

  const bot = botUsername();
  if (!bot) return json(500, { detail: "login service unavailable" });

  // The per-IP pending cap must never fall back to a shared bucket: one
  // client could then hold every slot and lock all other sign-ins out.
  const clientIp = clientIpFromHeaders(request.headers);
  if (!clientIp) return json(503, { detail: "login service unavailable" });

  try {
    const client = serviceClient();
    const requestId = await createLoginRequest(
      client,
      await sha256Hex(clientIp),
    );
    return json(200, {
      request_id: requestId,
      bot_username: bot,
      deep_link: `https://t.me/${bot}?start=${requestId}`,
    });
  } catch (error) {
    if (error instanceof RateLimitError) {
      return json(429, { detail: "too many pending login requests" });
    }
    console.error("login-start failed");
    return json(500, { detail: "login service error" });
  }
});
