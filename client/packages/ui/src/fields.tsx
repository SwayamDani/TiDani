import * as CheckboxPrimitive from "@radix-ui/react-checkbox";
import * as SelectPrimitive from "@radix-ui/react-select";
import * as SwitchPrimitive from "@radix-ui/react-switch";
import { Check, ChevronDown, Search, X } from "lucide-react";
import { useId, type InputHTMLAttributes, type ReactNode, type TextareaHTMLAttributes } from "react";

import { cn } from "./cn";

const control =
  "min-h-11 w-full rounded-md border border-line bg-surface px-3.5 text-base text-fg shadow-[inset_0_1px_2px_rgb(37_18_42/0.05)] transition-[border-color,box-shadow] duration-(--ti-motion-fast) placeholder:text-muted hover:border-accent/50 focus-visible:border-accent focus-visible:outline-none focus-visible:ring-4 focus-visible:ring-accent/25 aria-invalid:border-err";

interface FieldParts {
  label: ReactNode;
  /** Help shown under the control. */
  hint?: ReactNode;
  /** Shown instead of the hint, and marks the control invalid. */
  error?: ReactNode;
}

/** The label, hint and error around a control, wired up for screen readers. */
function Field({ id, label, hint, error, children }: FieldParts & { id: string; children: (describedBy: string | undefined) => ReactNode }) {
  const noteId = `${id}-note`;
  const note = error ?? hint;
  return (
    <div className="flex flex-col gap-1.5">
      <label htmlFor={id} className="text-sm font-medium">{label}</label>
      {children(note === undefined ? undefined : noteId)}
      {note !== undefined && (
        <p id={noteId} className={cn("text-sm", error === undefined ? "text-muted" : "text-err")}>{note}</p>
      )}
    </div>
  );
}

export type TextFieldProps = FieldParts & Omit<InputHTMLAttributes<HTMLInputElement>, "id">;

export function TextField({ label, hint, error, className, ...props }: TextFieldProps) {
  const id = useId();
  return (
    <Field id={id} label={label} hint={hint} error={error}>
      {(describedBy) => (
        <input id={id} aria-describedby={describedBy} aria-invalid={error === undefined ? undefined : true} className={cn(control, className)} {...props} />
      )}
    </Field>
  );
}

export type TextAreaFieldProps = FieldParts & Omit<TextareaHTMLAttributes<HTMLTextAreaElement>, "id">;

export interface SearchFieldProps extends Omit<InputHTMLAttributes<HTMLInputElement>, "id" | "type" | "value" | "onChange"> {
  /** Named for screen readers; the icon and placeholder show it. */
  label: string;
  value: string;
  onValueChange: (value: string) => void;
}

/** A search box, with a button that clears it once there is something to clear. */
export function SearchField({ label, value, onValueChange, className, ...props }: SearchFieldProps) {
  const id = useId();
  return (
    <div className={cn("flex min-h-11 items-center gap-2 rounded-md border border-line bg-surface ps-3.5 shadow-[inset_0_1px_2px_rgb(37_18_42/0.05)] transition-[border-color,box-shadow] hover:border-accent/50 focus-within:border-accent focus-within:ring-4 focus-within:ring-accent/25", className)}>
      <Search aria-hidden="true" className="size-4 shrink-0 text-muted" strokeWidth={1.75} />
      <label htmlFor={id} className="sr-only">{label}</label>
      <input
        id={id}
        type="search"
        value={value}
        onChange={(event) => { onValueChange(event.target.value); }}
        className="min-h-11 min-w-0 grow bg-transparent text-sm text-fg outline-none placeholder:text-muted [&::-webkit-search-cancel-button]:hidden"
        {...props}
      />
      {value !== "" && (
        <button type="button" aria-label="Clear search" onClick={() => { onValueChange(""); }} className="grid size-11 shrink-0 cursor-pointer place-items-center rounded-md text-muted hover:text-fg focus-visible:outline-2 focus-visible:outline-accent">
          <X aria-hidden="true" className="size-4" strokeWidth={1.75} />
        </button>
      )}
    </div>
  );
}

export function TextAreaField({ label, hint, error, className, ...props }: TextAreaFieldProps) {
  const id = useId();
  return (
    <Field id={id} label={label} hint={hint} error={error}>
      {(describedBy) => (
        <textarea id={id} aria-describedby={describedBy} aria-invalid={error === undefined ? undefined : true} className={cn(control, "min-h-24 py-2.5", className)} {...props} />
      )}
    </Field>
  );
}

export interface SelectOption {
  value: string;
  label: string;
}

export interface SelectFieldProps extends FieldParts {
  options: readonly SelectOption[];
  value?: string;
  defaultValue?: string;
  onValueChange?: (value: string) => void;
  placeholder?: string;
  disabled?: boolean;
}

export function SelectField({ label, hint, error, options, placeholder, ...props }: SelectFieldProps) {
  const id = useId();
  return (
    <Field id={id} label={label} hint={hint} error={error}>
      {(describedBy) => (
        <SelectPrimitive.Root {...props}>
          <SelectPrimitive.Trigger id={id} aria-describedby={describedBy} aria-invalid={error === undefined ? undefined : true} className={cn(control, "flex cursor-pointer items-center justify-between gap-2 text-left")}>
            <SelectPrimitive.Value {...(placeholder === undefined ? {} : { placeholder })} />
            <SelectPrimitive.Icon><ChevronDown size={18} aria-hidden="true" className="text-muted" /></SelectPrimitive.Icon>
          </SelectPrimitive.Trigger>
          <SelectPrimitive.Portal>
            <SelectPrimitive.Content position="popper" sideOffset={4} className="z-50 min-w-(--radix-select-trigger-width) overflow-hidden rounded-lg glass-strong p-1 text-fg">
              <SelectPrimitive.Viewport>
                {options.map((option) => (
                  <SelectPrimitive.Item key={option.value} value={option.value} className="flex min-h-11 cursor-pointer items-center justify-between gap-3 rounded-sm px-3 text-base outline-none select-none data-highlighted:bg-accent/12">
                    <SelectPrimitive.ItemText>{option.label}</SelectPrimitive.ItemText>
                    <SelectPrimitive.ItemIndicator><Check size={16} aria-hidden="true" className="text-accent" /></SelectPrimitive.ItemIndicator>
                  </SelectPrimitive.Item>
                ))}
              </SelectPrimitive.Viewport>
            </SelectPrimitive.Content>
          </SelectPrimitive.Portal>
        </SelectPrimitive.Root>
      )}
    </Field>
  );
}

export interface CheckboxFieldProps {
  label: ReactNode;
  description?: ReactNode;
  checked?: boolean;
  defaultChecked?: boolean;
  onCheckedChange?: (checked: boolean) => void;
  disabled?: boolean;
}

export function CheckboxField({ label, description, onCheckedChange, ...props }: CheckboxFieldProps) {
  const id = useId();
  return (
    <div className="flex items-start gap-3">
      <CheckboxPrimitive.Root
        id={id}
        {...(onCheckedChange === undefined ? {} : { onCheckedChange: (value: boolean | "indeterminate") => { onCheckedChange(value === true); } })}
        {...(description === undefined ? {} : { "aria-describedby": `${id}-note` })}
        className="mt-0.5 grid size-5.5 shrink-0 cursor-pointer place-items-center rounded-sm border border-line bg-surface focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent data-[state=checked]:border-accent data-[state=checked]:bg-accent"
        {...props}
      >
        <CheckboxPrimitive.Indicator><Check size={15} strokeWidth={3} aria-hidden="true" className="text-on-accent" /></CheckboxPrimitive.Indicator>
      </CheckboxPrimitive.Root>
      <div className="flex flex-col">
        <label htmlFor={id} className="cursor-pointer font-medium">{label}</label>
        {description !== undefined && <span id={`${id}-note`} className="text-sm text-muted">{description}</span>}
      </div>
    </div>
  );
}

export type SwitchFieldProps = CheckboxFieldProps;

/** An on/off setting: label and description on the left, the switch on the right. */
export function SwitchField({ label, description, ...props }: SwitchFieldProps) {
  const id = useId();
  return (
    <div className="flex items-center justify-between gap-4">
      <div className="flex flex-col">
        <label htmlFor={id} className="cursor-pointer font-medium">{label}</label>
        {description !== undefined && <span id={`${id}-note`} className="text-sm text-muted">{description}</span>}
      </div>
      <SwitchPrimitive.Root
        id={id}
        {...(description === undefined ? {} : { "aria-describedby": `${id}-note` })}
        className="relative inline-flex h-7 w-12 shrink-0 cursor-pointer items-center rounded-full border border-line bg-raised transition-colors duration-(--ti-motion-fast) focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent data-[state=checked]:border-accent data-[state=checked]:bg-accent"
        {...props}
      >
        <SwitchPrimitive.Thumb className="block size-5 translate-x-1 rounded-full bg-surface shadow-raised transition-transform duration-(--ti-motion-fast) data-[state=checked]:translate-x-6" />
      </SwitchPrimitive.Root>
    </div>
  );
}
