import { IconX } from "./Icons.tsx";

export interface ToastMessage {
  id: number;
  text: string;
  tone: "info" | "success" | "error";
}

interface ToastProps {
  toast: ToastMessage | null;
  dismissLabel?: string;
  onDismiss?: () => void;
}

export function Toast({
  toast,
  dismissLabel = "Dismiss notification",
  onDismiss,
}: ToastProps) {
  if (!toast) return null;
  const isError = toast.tone === "error";

  return (
    <div
      className={`toast tone-${toast.tone}`}
      role={isError ? "alert" : "status"}
      aria-live={isError ? "assertive" : "polite"}
    >
      {isError ? (
        <span className="status-err-mark" aria-hidden="true">
          <IconX size={9} />
        </span>
      ) : (
        <span
          className={`status-dot ${toast.tone === "success" ? "green" : "accent"}`}
          aria-hidden="true"
        />
      )}
      <span className="toast-text">{toast.text}</span>
      {onDismiss && (
        <button
          type="button"
          className="toast-close-btn chrome"
          onClick={onDismiss}
          aria-label={dismissLabel}
          title={dismissLabel}
        >
          <IconX size={10} />
        </button>
      )}
    </div>
  );
}
