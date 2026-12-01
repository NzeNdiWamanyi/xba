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

async function ipHashOf(request: Request): Promise<string> {
  return sha256Hex(clientIpFromHeaders(request.headers));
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
  try {
    const client = serviceClient();
    const requestId = await createLoginRequest(client, await ipHashOf(request));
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
