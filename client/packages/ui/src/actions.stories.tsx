import type { Meta, StoryObj } from "@storybook/react-vite";
import { Mic } from "lucide-react";

import { Button, IconButton } from "./button";

const meta = {
  title: "Actions/Button",
  component: Button,
  args: { children: "Add folder" },
  argTypes: { variant: { control: "inline-radio", options: ["primary", "secondary", "ghost", "danger"] } },
} satisfies Meta<typeof Button>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Primary: Story = { args: { variant: "primary", children: "Send" } };
export const Secondary: Story = { args: { variant: "secondary" } };
export const Ghost: Story = { args: { variant: "ghost", children: "Cancel" } };
export const Danger: Story = { args: { variant: "danger", children: "Delete team" } };
export const Disabled: Story = { args: { variant: "primary", children: "Send", disabled: true } };

export const AsLink: Story = {
  render: () => (
    <Button asChild variant="primary">
      <a href="#ask">Ask a question</a>
    </Button>
  ),
};

export const Icon: Story = {
  render: () => <IconButton label="Record a question" icon={<Mic size={20} strokeWidth={1.75} aria-hidden="true" />} />,
};
