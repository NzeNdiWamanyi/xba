import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import App from "./App";

afterEach(() => { vi.restoreAllMocks(); vi.useRealTimers(); });

test("shows Telegram sign-in when no session exists", async () => {
  vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response("{}", { status: 401 }));
  render(<App />);
  expect(await screen.findByRole("button", { name: "Sign in with Telegram" })).toBeInTheDocument();
});

test("signs in after Telegram approves and can sign out", async () => {
  let signedIn = false;
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
    const url = String(input);
    if (url === "/api/me") return signedIn ? new Response(JSON.stringify({ telegram_username: "alice" })) : new Response("{}", { status: 401 });
    if (url === "/api/auth/config") return new Response(JSON.stringify({ supabase_url: "https://example.test", anon_key: "anon" }));
    if (url.endsWith("/login-start")) return new Response(JSON.stringify({ request_id: "request-1", deep_link: "https://t.me/xba" }));
    if (url.endsWith("/login-poll")) return new Response(JSON.stringify({ status: "approved", device_token: "device" }));
    if (url === "/auth/session" && init?.method === "POST") {
      signedIn = true;
      Object.defineProperty(document, "cookie", { configurable: true, value: "xba_csrf=csrf" });
      return new Response("{}");
    }
    if (url === "/auth/session" && init?.method === "DELETE") {
      signedIn = false;
      Object.defineProperty(document, "cookie", { configurable: true, value: "" });
      return new Response(null, { status: 204 });
    }
    return new Response("{}", { status: 200 });
  });
  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "Sign in with Telegram" }));
  expect(await screen.findByText("Welcome, alice", {}, { timeout: 4_000 })).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Sign out" }));
  await waitFor(() => expect(screen.getByRole("button", { name: "Sign in with Telegram" })).toBeInTheDocument());
});

test("shows the denied message when Telegram rejects sign-in", async () => {
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
    const url = String(input);
    if (url === "/api/me") return new Response("{}", { status: 401 });
    if (url === "/api/auth/config") return new Response(JSON.stringify({ supabase_url: "https://example.test", anon_key: "anon" }));
    if (url.endsWith("/login-start")) return new Response(JSON.stringify({ request_id: "request-1", deep_link: "https://t.me/xba" }));
    if (url.endsWith("/login-poll")) return new Response(JSON.stringify({ status: "denied" }));
    return new Response("{}", { status: 200 });
  });
  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "Sign in with Telegram" }));
  expect(await screen.findByText("The sign-in request was denied.", {}, { timeout: 4_000 })).toBeInTheDocument();
});

test("shows the expired message when the login request times out server-side", async () => {
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
    const url = String(input);
    if (url === "/api/me") return new Response("{}", { status: 401 });
    if (url === "/api/auth/config") return new Response(JSON.stringify({ supabase_url: "https://example.test", anon_key: "anon" }));
    if (url.endsWith("/login-start")) return new Response(JSON.stringify({ request_id: "request-1", deep_link: "https://t.me/xba" }));
    if (url.endsWith("/login-poll")) return new Response(JSON.stringify({ status: "expired" }), { status: 410 });
    return new Response("{}", { status: 200 });
  });
  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "Sign in with Telegram" }));
  expect(await screen.findByText("The sign-in request expired. Try again.", {}, { timeout: 4_000 })).toBeInTheDocument();
});

test("shows an error when logout fails", async () => {
  vi.spyOn(globalThis, "fetch").mockImplementation(async (_input, init) => {
    if (init?.method === "DELETE") return new Response("{}", { status: 503 });
    return new Response(JSON.stringify({ telegram_username: "alice" }));
  });
  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "Sign out" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("Could not sign out");
});
