import { IconX } from "./Icons.tsx";

export interface ToastMessage {
  id: number;
  text: string;
  tone: "info" | "success" | "error";
}

interface ToastProps {
  toast: ToastMessage | null;
}

export function Toast({ toast }: ToastProps) {
  if (!toast) return null;
  return (
    <div className="toast" role="status" aria-live="polite">
      {toast.tone === "error" ? (
        <span className="status-err-mark">
          <IconX size={9} />
        </span>
      ) : (
        <span
          className={`status-dot ${toast.tone === "success" ? "green" : "accent"}`}
        />
      )}
      <span>{toast.text}</span>
    </div>
  );
}
