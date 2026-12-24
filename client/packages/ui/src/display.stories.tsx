import type { Meta, StoryObj } from "@storybook/react-vite";

import noFiles from "../../../../brand/illustrations/no-files-light.svg";
import { Button } from "./button";
import { Avatar, Badge, Card, EmptyState, Skeleton, Status, Table, Td, Th, VisuallyHidden } from "./display";

const meta = { title: "Display/Basics", parameters: { layout: "padded" } } satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

export const Statuses: Story = {
  render: () => (
    <div className="flex flex-wrap gap-6">
      <Status tone="ok">Sharing</Status>
      <Status tone="warn">Stepped away</Status>
      <Status tone="err">Didn't finish</Status>
      <Status tone="off">Not sharing</Status>
    </div>
  ),
};

export const Badges: Story = {
  render: () => (
    <div className="flex flex-wrap gap-2">
      <Badge>Finance team</Badge>
      <Badge>Member</Badge>
      <Badge tone="accent">Current</Badge>
    </div>
  ),
};

export const People: Story = {
  render: () => (
    <Card className="max-w-md">
      {["Priya Nair", "Tom Okafor", "Lena Schmidt"].map((name) => (
        <div key={name} className="flex items-center gap-3">
          <Avatar name={name} />
          <span className="font-bold">{name}</span>
        </div>
      ))}
    </Card>
  ),
};

export const ComputersTable: Story = {
  render: () => (
    <Table>
      <thead>
        <tr><Th>Computer</Th><Th>Status</Th><Th>Who can use it</Th><Th><VisuallyHidden>Actions</VisuallyHidden></Th></tr>
      </thead>
      <tbody>
        <tr><Td className="font-mono text-sm">finance-laptop</Td><Td><Status tone="ok">Sharing</Status></Td><Td><Badge>Finance team</Badge></Td><Td className="text-right"><Button>Manage</Button></Td></tr>
        <tr><Td className="font-mono text-sm">legal-mac</Td><Td><Status tone="warn">Stepped away</Status></Td><Td><Badge>Leadership</Badge></Td><Td className="text-right"><Button>Manage</Button></Td></tr>
      </tbody>
    </Table>
  ),
};

export const Empty: Story = {
  render: () => (
    <Card className="max-w-sm">
      <EmptyState illustration={<img src={noFiles} alt="" width={160} height={100} />} title="Nothing shared yet" action={<Button variant="primary">Add folder</Button>}>
        Add a folder to let your workspace ask about it.
      </EmptyState>
    </Card>
  ),
};

export const Loading: Story = {
  render: () => (
    <Card className="max-w-sm" aria-busy="true">
      <p className="font-bold">Reading your question</p>
      <Skeleton className="w-full" />
      <Skeleton className="w-5/6" />
      <Skeleton className="w-3/5" />
    </Card>
  ),
};
