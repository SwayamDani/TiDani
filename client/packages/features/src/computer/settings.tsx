// Settings, "This computer" (canvas: Settings): whether it's sharing, starting and stopping it,
// keeping it sharing after the window closes, and its name. Desktop only.

import { Button, TextField } from "@tidani/ui";
import { useMutation } from "@tanstack/react-query";
import { useState, type SubmitEvent } from "react";

import { FormError } from "../pages/auth-frame";
import { Pill } from "../knowledge/states";
import { RowText, Section, row } from "../settings/section";
import { StartingUpSwitches, PrimaryAction } from "./controls";
import { useThisComputer, type ThisComputer } from "./context";

const message = (err: unknown): string | undefined => (err instanceof Error ? err.message : undefined);

export function ComputerSettings() {
  const computer = useThisComputer();
  if (computer === null) return null;
  return (
    <Section title="This computer" description="Whether this computer is sharing its files with your workspace.">
      <Sharing computer={computer} />
      {computer.status?.state !== "not_set_up" && <StartingUpSwitches computer={computer} />}
      {computer.status?.name != null && <Rename computer={computer} name={computer.status.name} />}
    </Section>
  );
}

function Sharing({ computer }: { computer: ThisComputer }) {
  const about = computer.described;
  return (
    <div className={row}>
      <div className="flex min-w-0 flex-col gap-1">
        <div><Pill tone={about.tone}>{about.short}</Pill></div>
        <span className="text-sm text-muted">{about.long}</span>
      </div>
      <div className="flex flex-wrap items-center gap-2">
        <PrimaryAction computer={computer} setUpLabel="Set up" />
      </div>
    </div>
  );
}

function Rename({ computer, name }: { computer: ThisComputer; name: string }) {
  const [editing, setEditing] = useState(false);
  const [value, setValue] = useState(name);
  const save = useMutation({ mutationFn: () => computer.register(value.trim()), onSuccess: () => { setEditing(false); } });

  if (!editing) {
    return (
      <div className={row}>
        <RowText title="Computer name"><span className="break-all">{name}</span></RowText>
        <Button onClick={() => { setValue(name); setEditing(true); }}>Rename</Button>
      </div>
    );
  }
  const submit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (value.trim() !== "") save.mutate();
  };
  return (
    <form className="flex flex-col gap-3 py-4" onSubmit={submit} noValidate>
      <TextField label="Computer name" autoComplete="off" spellCheck={false} value={value} onChange={(e) => { setValue(e.target.value); }} />
      <FormError message={message(save.error)} />
      <div className="flex flex-wrap justify-end gap-2">
        <Button type="button" variant="ghost" onClick={() => { setEditing(false); }}>Cancel</Button>
        <Button type="submit" variant="primary" disabled={save.isPending || value.trim() === ""}>{save.isPending ? "Saving…" : "Save"}</Button>
      </div>
    </form>
  );
}
