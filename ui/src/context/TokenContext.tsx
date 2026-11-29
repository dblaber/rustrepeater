import { createContext, useContext, useSyncExternalStore, type ReactNode } from "react";
import { auth, type AuthApi } from "../authStore";

/**
 * React's view of the credential store (`ui/src/authStore.ts`). The store owns
 * the values and the web storage that holds them; this only makes components
 * re-render when one of them moves.
 *
 * `useToken()` keeps its name and its `token`/`setToken`/`clearToken` shape,
 * because the pages that pass the bearer token to a request are many and were
 * right the first time; the admin-password half is what the sign-in gate adds.
 */
const Ctx = createContext<AuthApi | null>(null);

/**
 * What a render depends on: how long the token is, whether a password is held,
 * and whether the daemon refused. Length and presence — not the values, which
 * must not end up in a string a devtools profile or an error boundary prints.
 */
function snapshot(): string {
  return `${auth.token?.length ?? 0}:${auth.hasPassword ? 1 : 0}:${auth.isDenied() ? 1 : 0}`;
}

export function TokenProvider({ children }: { children: ReactNode }) {
  return <Ctx.Provider value={auth}>{children}</Ctx.Provider>;
}

export function useToken(): AuthApi {
  useSyncExternalStore(auth.subscribe, snapshot);
  const api = useContext(Ctx);
  if (!api) throw new Error("useToken must be used inside <TokenProvider>");
  return api;
}
