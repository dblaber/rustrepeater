import type { ReactNode } from "react";

export interface PageTitleProps {
  title: ReactNode;
  summary?: ReactNode;
  help?: ReactNode;
  children?: ReactNode;
}

/**
 * A page head with the short description visible and the longer one behind a
 * native disclosure. `children` is the right-side control cluster, exactly as
 * `.page-head` already lays it out.
 */
export function PageTitle({ title, summary, help, children }: PageTitleProps) {
  return (
    <div className="page-head">
      <div>
        {/* The title line holds the heading and the disclosure side by side, so
            the summary below owns the full column width: keeping the pill after
            the summary pushed it onto a third line the moment the right-hand
            controls narrowed the column. Open, it takes the whole line and the
            body reads under the heading it explains. */}
        <div className="ph-title">
          <h1>{title}</h1>
          {help ? (
            <details className="page-help">
              <summary>
                <span className="ph-glyph" aria-hidden="true">?</span>
                <span className="ph-word">Help</span>
              </summary>
              <div className="page-help-body">{help}</div>
            </details>
          ) : null}
        </div>
        {summary ? <div className="sub">{summary}</div> : null}
      </div>
      {children}
    </div>
  );
}
