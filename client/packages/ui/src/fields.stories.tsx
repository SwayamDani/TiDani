import type { Meta, StoryObj } from "@storybook/react-vite";

import { useState } from "react";

import { CheckboxField, SearchField, SelectField, SwitchField, TextAreaField, TextField } from "./fields";

const meta = { title: "Forms/Fields", parameters: { layout: "padded" } } satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

const teams = [
  { value: "finance", label: "Finance" },
  { value: "top", label: "Acme Health (top level)" },
  { value: "leadership", label: "Leadership" },
];

export const Text: Story = {
  render: () => (
    <div className="flex max-w-sm flex-col gap-5">
      <TextField label="Work email" type="email" autoComplete="email" placeholder="you@company.com" />
      <TextField label="Team name" defaultValue="Accounts payable" hint="People see this name in TiDani." />
      <TextField label="Work email" defaultValue="priya@" error="Enter a full email address, like priya@acme.example." />
    </div>
  ),
};

export const LongText: Story = {
  render: () => (
    <div className="max-w-sm">
      <TextAreaField label="What this team works on" hint="Optional. Helps TiDani ask the right computers." defaultValue="Supplier invoices, payment runs and vendor contracts." />
    </div>
  ),
};

export const Select: Story = {
  render: () => (
    <div className="max-w-sm">
      <SelectField label="Inside" options={teams} defaultValue="finance" hint="A team can't be moved to another place later." />
    </div>
  ),
};

export const Choices: Story = {
  render: () => (
    <div className="flex max-w-md flex-col gap-5">
      <CheckboxField label="The whole file" description="Every part of it follows this rule" defaultChecked />
      <SwitchField label="Keep sharing when TiDani closes" description="Your workspace can still use these files after you close the window" defaultChecked />
    </div>
  ),
};

function SearchDemo() {
  const [value, setValue] = useState("denver");
  return <SearchField label="Search conversations" placeholder="Search conversations" value={value} onValueChange={setValue} />;
}

export const Searching: Story = {
  render: () => (
    <div className="max-w-sm">
      <SearchDemo />
    </div>
  ),
};
