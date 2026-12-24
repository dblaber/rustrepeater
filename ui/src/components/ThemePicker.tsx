import { Monitor, Moon, Sun } from "lucide-react";
import { useTheme, type ThemeChoice } from "../theme";
import "../styles/theme.css";

/**
 * Three-way theme control: **Auto** follows the OS, **Dark** and **Light** pin
 * the page. The rule the whole dashboard's design rests on — state is never
 * carried by colour alone — is why each option is a word plus a glyph and the
 * chosen one carries `aria-pressed` and full weight, not just a tint.
 *
 * `compact` is the desk session bar's shape (one noun plus three words, no
 * sentence, no glyph); the phone's More sheet passes nothing and gets the full
 * three columns with the resolved answer under it, because a phone user has no
 * hover titles and needs to know what Auto resolved to *now*.
 *
 * It is not a `<select>`: three short options deserve their targets visible at
 * once, and the control has to be reachable on every page without a menu.
 */
export function ThemePicker({ compact, onPicked }: { compact?: boolean; onPicked?: () => void }) {
  const { choice, resolved, setTheme } = useTheme();
  const pick = (next: ThemeChoice) => {
    setTheme(next);
    // A sheet that stays open after a choice hides the change it just made; the
    // page behind moves either way, so this only closes a panel opened from the
    // phone's More menu.
    onPicked?.();
  };
  const options: Array<{ id: ThemeChoice; label: string; Icon: typeof Sun }> = [
    { id: "auto", label: "Auto", Icon: Monitor },
    { id: "dark", label: "Dark", Icon: Moon },
    { id: "light", label: "Light", Icon: Sun },
  ];
  return (
    <div className={`theme${compact ? " theme-compact" : ""}`}>
      {compact ? (
        /* The bar's copy is three words in a box, and a bare "Auto" beside
           `Install` and `Logout` is a mystery: one noun names the group. The
           group carries its own accessible label, so this one is decorative. */
        <span className="theme-word" aria-hidden="true">
          Theme
        </span>
      ) : (
        <p className="theme-lead">
          <b>Theme</b>
          <span>Auto follows this device’s theme; Dark and Light choose one.</span>
        </p>
      )}
      <div className="theme-seg" role="group" aria-label="Theme">
        {options.map(({ id, label, Icon }) => {
          const on = choice === id;
          return (
            <button
              key={id}
              type="button"
              className={`theme-pick${on ? " on" : ""}`}
              aria-pressed={on}
              title={
                id === "auto"
                  ? `Auto — follow this device (${resolved} right now)`
                  : id === "dark"
                    ? "Dark — use the dark theme"
                    : "Light — use the light theme"
              }
              onClick={() => pick(id)}
            >
              <Icon size={15} aria-hidden="true" />
              <span>{label}</span>
            </button>
          );
        })}
      </div>
      {compact ? null : (
        <p className="theme-state">
          {/* The resolved value is a sentence, never a swatch: a colour chip
              alone would be the state-carried-by-colour bug this UI forbids. */}
          Now <b>{resolved}</b>
          {choice === "auto" ? " — from this device" : " — selected here"}.
        </p>
      )}
    </div>
  );
}
