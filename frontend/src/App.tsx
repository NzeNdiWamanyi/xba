import { useCallback, useEffect, useState } from "react";
import { LoginCard } from "./components/auth/LoginCard";
import { fetchMe, logout } from "./lib/auth";
import type { CurrentUser } from "./lib/auth";

function App() {
  const [user, setUser] = useState<CurrentUser | null>(null);
  const [checking, setChecking] = useState(true);
  const [error, setError] = useState("");
  const refreshUser = useCallback(async () => {
    setUser(await fetchMe());
  }, []);

  useEffect(() => {
    void refreshUser().finally(() => setChecking(false));
  }, [refreshUser]);

  async function signOut() {
    setError("");
    try {
      await logout();
      setUser(null);
    } catch {
      setError("Could not sign out. Please try again.");
    }
  }

  return (
    <main className="flex min-h-svh flex-col items-center justify-center bg-background px-4 text-foreground">
      {checking ? <p role="status">Checking your session…</p> : user ? (
        <section className="w-full max-w-xl rounded-xl border bg-card p-8 text-card-foreground shadow-sm">
          <p className="text-sm font-medium uppercase tracking-[0.2em] text-muted-foreground">XBA</p>
          <h1 className="mt-3 text-2xl font-semibold">Welcome, {user.telegram_username}</h1>
          <p className="mt-2 text-sm text-muted-foreground">Your workspace is ready.</p>
          <button className="mt-6 rounded-md border px-4 py-2 font-medium" onClick={() => void signOut()}>Sign out</button>
          {error && <p className="mt-3 text-sm text-destructive" role="alert">{error}</p>}
        </section>
      ) : <LoginCard onSignedIn={refreshUser} />}
    </main>
  );
}

export default App;
