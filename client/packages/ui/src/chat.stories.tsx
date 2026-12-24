import type { Meta, StoryObj } from "@storybook/react-vite";

import { Logo, Mark } from "./brand";
import { Citation, QuestionBubble, SourceCard } from "./chat";
import { Status } from "./display";

const meta = { title: "Chat/Answer", parameters: { layout: "padded" } } satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

export const Answer: Story = {
  render: () => (
    <div className="flex max-w-2xl flex-col gap-5">
      <QuestionBubble>What changed in the Q3 plan?</QuestionBubble>
      <div className="flex flex-col gap-3">
        <h2 className="text-xl font-bold">The Q3 revenue target went up 12%</h2>
        <p className="text-base">
          The plan raises the revenue target by 12% <Citation n={1} href="#source-1" /> and moves the Denver launch to October <Citation n={2} href="#source-2" />.
        </p>
      </div>
      <div className="grid grid-cols-2 gap-2.5">
        <SourceCard id="source-1" n={1} path="Reports/q3-plan.pdf" computer="finance-laptop" />
        <SourceCard id="source-2" n={2} path="Projects/denver/launch-notes.docx" computer="ops-desktop" />
      </div>
      <Status tone="ok">2 computers answered</Status>
    </div>
  ),
};

export const Streaming: Story = {
  render: () => (
    <p className="max-w-2xl text-base">
      The plan raises the revenue target by 12% <Citation n={1} /> and moves the Denver launch
    </p>
  ),
};

export const Brand: Story = {
  render: () => (
    <div className="flex items-end gap-6">
      <Logo />
      <Mark size={48} label="TiDani" />
      <Mark size={24} />
      <Mark size={16} />
    </div>
  ),
};
