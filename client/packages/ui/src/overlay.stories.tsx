import type { Meta, StoryObj } from "@storybook/react-vite";

import { Button } from "./button";
import { SelectField, TextAreaField, TextField } from "./fields";
import { Dialog, DialogClose, DialogContent, DialogTrigger, Tabs, TabsContent, TabsList, TabsTrigger } from "./overlay";

const meta = { title: "Overlays/Dialog and tabs", parameters: { layout: "padded" } } satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

export const CreateTeam: Story = {
  render: () => (
    <Dialog defaultOpen>
      <DialogTrigger asChild><Button variant="primary">Add team</Button></DialogTrigger>
      <DialogContent
        title="Create a team"
        footer={
          <>
            <DialogClose asChild><Button>Cancel</Button></DialogClose>
            <Button variant="primary">Create team</Button>
          </>
        }
      >
        <TextField label="Team name" defaultValue="Accounts payable" />
        <SelectField label="Inside" defaultValue="finance" hint="A team can't be moved to another place later." options={[{ value: "finance", label: "Finance" }, { value: "top", label: "Acme Health (top level)" }]} />
        <TextAreaField label="What this team works on" hint="Optional. Helps TiDani ask the right computers." />
      </DialogContent>
    </Dialog>
  ),
};

export const WorkspaceTabs: Story = {
  render: () => (
    <Tabs defaultValue="people">
      <TabsList aria-label="Workspace">
        <TabsTrigger value="people">People</TabsTrigger>
        <TabsTrigger value="computers">Computers</TabsTrigger>
        <TabsTrigger value="activity">Activity</TabsTrigger>
        <TabsTrigger value="analytics">Analytics</TabsTrigger>
        <TabsTrigger value="billing">Billing</TabsTrigger>
      </TabsList>
      <TabsContent value="people" className="pt-4">People and teams</TabsContent>
      <TabsContent value="computers" className="pt-4">Computers</TabsContent>
      <TabsContent value="activity" className="pt-4">Activity</TabsContent>
      <TabsContent value="analytics" className="pt-4">Analytics</TabsContent>
      <TabsContent value="billing" className="pt-4">Billing</TabsContent>
    </Tabs>
  ),
};
