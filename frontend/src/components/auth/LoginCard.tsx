import { useState } from "react";
import {
  createSession, getAuthConfig, LOGIN_POLL_ATTEMPTS, LOGIN_POLL_INTERVAL_MS,
  pollLogin, startLogin,
} from "../../lib/auth";

type Props = { onSignedIn: () => Promise<void> };

export function LoginCard({ onSignedIn }: Props) {
  const [deepLink, setDeepLink] = useState<string>();
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");

  async function signIn() {
    setBusy(true);
    setMessage("Open Telegram and approve the sign-in request.");
    try {
      const config = await getAuthConfig();
      const request = await startLogin(config);
      setDeepLink(request.deep_link);
      for (let attempt = 0; attempt < LOGIN_POLL_ATTEMPTS; attempt += 1) {
        await new Promise((resolve) => window.setTimeout(resolve, LOGIN_POLL_INTERVAL_MS));
        const result = await pollLogin(config, request.request_id);
        if (result.status === "approved" && result.device_token) {
          await createSession(result.device_token);
          await onSignedIn();
          setMessage("");
          return;
        }
        if (result.status === "denied" || result.status === "expired") {
          setMessage(result.status === "denied" ? "The sign-in request was denied." : "The sign-in request expired. Try again.");
          return;
        }
      }
      setMessage("The sign-in request timed out. Try again.");
    } catch {
      setMessage("Sign-in is unavailable right now. Try again.");
    } finally {
      setBusy(false);
    }
  }

  return (
    <section className="w-full max-w-md rounded-xl border bg-card p-8 text-card-foreground shadow-sm">
      <p className="text-sm font-medium uppercase tracking-[0.2em] text-muted-foreground">XBA</p>
      <h1 className="mt-3 text-2xl font-semibold">Sign in to your workspace</h1>
      <p className="mt-2 text-sm text-muted-foreground">Use your approved Telegram account to securely access your browser sessions.</p>
      <button className="mt-6 w-full rounded-md bg-primary px-4 py-3 font-medium text-primary-foreground disabled:opacity-60" onClick={signIn} disabled={busy}>
        {busy ? "Waiting for Telegram approval…" : "Sign in with Telegram"}
      </button>
      {deepLink && <a className="mt-4 block text-center text-sm underline" href={deepLink} target="_blank" rel="noreferrer">Open Telegram sign-in</a>}
      {message && <p className="mt-4 text-center text-sm text-muted-foreground" role="status">{message}</p>}
    </section>
  );
}
