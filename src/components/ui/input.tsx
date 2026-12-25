"use client";

import * as React from "react";
import { Input as BaseInput } from "@base-ui/react/input";
import { cn } from "@/lib/utils";

export const inputClass =
  "h-8 w-full min-w-0 rounded-lg border border-input bg-transparent text-sm text-foreground outline-none transition-colors px-2.5 py-1 placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:bg-input/50 disabled:opacity-50 aria-invalid:border-destructive aria-invalid:ring-3 aria-invalid:ring-destructive/20 data-[invalid]:border-destructive dark:bg-input/30";

const noop = () => () => {};

function omit<T extends object, K extends keyof T>(obj: T, keys: K[]): Omit<T, K> {
  const out = { ...obj };
  for (const k of keys) delete out[k];
  return out;
}
/** Whether the browser can mask a text field (-webkit-text-security). Assumed on the server. */
function useTextSecurity() {
  return React.useSyncExternalStore(
    noop,
    () => typeof CSS !== "undefined" && CSS.supports("-webkit-text-security", "disc"),
    () => true,
  );
}

/** Browser tests set window.__SERVE_E2E__ so they can fill fields without clicking them first. */
function useAutomatedBrowser() {
  return React.useSyncExternalStore(
    noop,
    () => typeof window !== "undefined" && (window as { __SERVE_E2E__?: boolean }).__SERVE_E2E__ === true,
    () => false,
  );
}

/** Whether `el` submits `form` when clicked: a submit button of that form, wherever it sits. */
function submitsForm(el: EventTarget | null, form: HTMLFormElement) {
  const button = el instanceof Element ? el.closest("button, input") : null;
  return (button instanceof HTMLButtonElement || button instanceof HTMLInputElement) && (button.type === "submit" || button.type === "image") && button.form === form;
}

/** Values that mark a real sign-in field, where the browser's password manager should help. */
const ACCOUNT_AUTOCOMPLETE = new Set(["username", "email", "current-password", "new-password", "one-time-code", "name"]);

/**
 * Text input. Browsers and password managers stay out of it unless it is a
 * real account field (autoComplete="email", "current-password"…): otherwise
 * Chrome treats any text + password pair as a login form and fills in saved
 * credentials. Secret fields (type="password") are masked with CSS instead,
 * so they are not detected as passwords at all.
 */
export const Input = React.forwardRef<HTMLInputElement, React.ComponentProps<typeof BaseInput>>(function Input({ className, type, autoComplete, ...props }, ref) {
  const masking = useTextSecurity();
  const automated = useAutomatedBrowser();
  const [touched, setArmed] = React.useState(false);
  const armed = touched || automated;
  const account = typeof autoComplete === "string" && autoComplete.split(" ").some((t) => ACCOUNT_AUTOCOMPLETE.has(t));
  const own = React.useRef<HTMLInputElement | null>(null);
  const setRef = React.useCallback(
    (el: HTMLInputElement | null) => {
      own.current = el;
      if (typeof ref === "function") ref(el);
      else if (ref) ref.current = el;
    },
    [ref],
  );
  const keepReadOnly = !!props.readOnly;
  // Read-only fields are left out of form validation (required, type="email", minLength…). Arm an
  // untouched field as its form is submitted, before the browser validates: a click on a submit
  // button or Enter in one of its fields. Set on the element too, since React renders too late.
  React.useEffect(() => {
    if (armed || account) return;
    // Focused (autoFocus) before React was ready to hear it: typing must work.
    if (document.activeElement === own.current) setArmed(true);
    const arm = (e: Event) => {
      const input = own.current;
      const form = input?.form;
      if (!input || !form) return;
      const submitting = e.type === "keydown" ? (e as KeyboardEvent).key === "Enter" && (e.target as HTMLInputElement | null)?.form === form : submitsForm(e.target, form);
      if (!submitting) return;
      if (!keepReadOnly) input.readOnly = false;
      setArmed(true);
    };
    document.addEventListener("click", arm, true);
    document.addEventListener("keydown", arm, true);
    return () => {
      document.removeEventListener("click", arm, true);
      document.removeEventListener("keydown", arm, true);
    };
  }, [armed, account, keepReadOnly]);
  if (account) return <BaseInput ref={ref} type={type} autoComplete={autoComplete} className={cn(inputClass, className as string)} {...props} />;
  const secret = type === "password";
  // Without CSS masking support, fall back to a password field that managers never fill.
  const masked = secret && masking;
  return (
    <BaseInput
      ref={setRef}
      type={masked ? "text" : type}
      autoComplete={autoComplete ?? (secret && !masked ? "new-password" : "off")}
      autoCorrect="off"
      autoCapitalize="off"
      spellCheck={secret ? false : props.spellCheck}
      data-1p-ignore=""
      data-lpignore="true"
      data-bwignore=""
      data-form-type="other"
      // Chrome ignores autocomplete="off" but never autofills read-only fields:
      // stay read-only until the person reaches for the field.
      readOnly={props.readOnly || !armed}
      onPointerDown={(e) => {
        setArmed(true);
        props.onPointerDown?.(e);
      }}
      onFocus={(e) => {
        setArmed(true);
        props.onFocus?.(e);
      }}
      className={cn(inputClass, masked && "[-webkit-text-security:disc]", !armed && !props.readOnly && "read-only:cursor-text", className as string)}
      {...omit(props, ["readOnly", "onPointerDown", "onFocus"])}
    />
  );
});

export const Textarea = React.forwardRef<HTMLTextAreaElement, React.TextareaHTMLAttributes<HTMLTextAreaElement>>(function Textarea({ className, ...props }, ref) {
  return <textarea ref={ref} className={cn(inputClass, "h-auto min-h-24 py-2 leading-relaxed", className)} {...props} />;
});

/** Input with a fixed prefix/suffix, e.g. https:// or .example.com */
export function InputGroup({ prefix, suffix, className, children }: { prefix?: React.ReactNode; suffix?: React.ReactNode; className?: string; children: React.ReactNode }) {
  return (
    <div
      className={cn(
        "flex h-8 items-stretch overflow-hidden rounded-lg border border-input transition-colors focus-within:border-ring focus-within:ring-3 focus-within:ring-ring/50 dark:bg-input/30 [&_input]:h-full [&_input]:rounded-none [&_input]:border-0 [&_input]:bg-transparent [&_input]:ring-0 [&_input]:focus-visible:ring-0",
        className,
      )}
    >
      {/* Never squeezed onto two lines by a narrow field. */}
      {prefix && <span className="flex flex-none items-center whitespace-nowrap pl-2.5 text-sm text-muted-foreground">{prefix}</span>}
      {children}
      {suffix && <span className="flex flex-none items-center whitespace-nowrap pr-2.5 text-sm text-muted-foreground">{suffix}</span>}
    </div>
  );
}
