import { createContext, useContext, useEffect, useState, type ReactNode } from "react";

const KEY = "rustrepeater.token";

export interface TokenApi {
  /** Trimmed token, or null when none is known/set. */
  token: string | null;
  setToken: (t: string) => void;
  clearToken: () => void;
}

const Ctx = createContext<TokenApi | null>(null);

export function TokenProvider({ children }: { children: ReactNode }) {
  const [token, setTokenState] = useState<string | null>(() => {
    const raw = window.localStorage.getItem(KEY);
    return raw ? raw.trim() || null : null;
  });

  useEffect(() => {
    if (token) window.localStorage.setItem(KEY, token);
    else window.localStorage.removeItem(KEY);
  }, [token]);

  const setToken = (t: string) => {
    const trimmed = t.trim();
    setTokenState(trimmed.length > 0 ? trimmed : null);
  };

  const clearToken = () => setTokenState(null);

  return <Ctx.Provider value={{ token, setToken, clearToken }}>{children}</Ctx.Provider>;
}

export function useToken(): TokenApi {
  const api = useContext(Ctx);
  if (!api) throw new Error("useToken must be used inside <TokenProvider>");
  return api;
}
