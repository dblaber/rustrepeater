import { createContext, useContext, useSyncExternalStore, type ReactNode } from "react";
import { auth, type AuthApi } from "../authStore";

/**
 * React's view of the credential store (`ui/src/authStore.ts`). The store owns
 * the value and the web storage that holds it; this only makes components
 * re-render when it moves.
 */
const Ctx = createContext<AuthApi | null>(null);

/**
 * What a render depends on: the store's credential counter, whether it holds a
 * password, whether the daemon refused, and whether the daemon asked at all.
 * A counter and three flags — never the password, which must not end up in a
 * string a devtools profile or an error boundary prints.
 */
function snapshot(): string {
  return `${auth.version()}:${auth.hasPassword ? 1 : 0}:${auth.isDenied() ? 1 : 0}:${String(auth.needed())}`;
}

export function AuthProvider({ children }: { children: ReactNode }) {
  return <Ctx.Provider value={auth}>{children}</Ctx.Provider>;
}

export function useAuth(): AuthApi {
  useSyncExternalStore(auth.subscribe, snapshot);
  const api = useContext(Ctx);
  if (!api) throw new Error("useAuth must be used inside <AuthProvider>");
  return api;
}
