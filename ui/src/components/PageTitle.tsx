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
        <h1>{title}</h1>
        {summary ? <div className="sub">{summary}</div> : null}
        {help ? (
          <details className="page-help">
            <summary aria-label="Page help">?</summary>
            <div className="page-help-body">{help}</div>
          </details>
        ) : null}
      </div>
      {children}
    </div>
  );
}
