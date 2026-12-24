import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import markPlum from "../../../../brand/logos/mark-plum.svg?raw";
import markSmallPlum from "../../../../brand/logos/mark-small-plum.svg?raw";
import { expectAccessible } from "../test/setup";
import {
  Avatar,
  Button,
  CheckboxField,
  Citation,
  Dialog,
  DialogContent,
  DialogTrigger,
  EmptyState,
  IconButton,
  initials,
  MARK,
  Mark,
  SelectField,
  SourceCard,
  Status,
  SwitchField,
  Table,
  Tabs,
  TabsContent,
  TabsList,
  TabsTrigger,
  Td,
  TextField,
  Th,
} from "./index";

describe("Button", () => {
  it("is a button that doesn't submit forms by default", () => {
    render(<Button>Save</Button>);
    expect(screen.getByRole("button", { name: "Save" })).toHaveAttribute("type", "button");
  });

  it("can take the look of a button on a link", async () => {
    render(<Button asChild variant="primary"><a href="/ask">Ask</a></Button>);
    expect(screen.getByRole("link", { name: "Ask" })).toHaveAttribute("href", "/ask");
    await expectAccessible();
  });

  it("names an icon-only button for screen readers", async () => {
    render(<IconButton label="Record a question" icon={<svg aria-hidden="true" />} />);
    expect(screen.getByRole("button", { name: "Record a question" })).toBeInTheDocument();
    await expectAccessible();
  });
});

describe("fields", () => {
  it("labels a text field and ties its hint to it", async () => {
    render(<TextField label="Work email" hint="We'll send a code here" />);
    const input = screen.getByLabelText("Work email");
    expect(input).toHaveAccessibleDescription("We'll send a code here");
    expect(input).not.toHaveAttribute("aria-invalid");
    await expectAccessible();
  });

  it("shows an error instead of the hint and marks the field invalid", () => {
    render(<TextField label="Work email" hint="Hint" error="Enter an email address" />);
    const input = screen.getByLabelText("Work email");
    expect(input).toHaveAttribute("aria-invalid", "true");
    expect(input).toHaveAccessibleDescription("Enter an email address");
    expect(screen.queryByText("Hint")).not.toBeInTheDocument();
  });

  it("labels a select by its trigger", async () => {
    render(<SelectField label="Theme" defaultValue="system" options={[{ value: "system", label: "Match system" }, { value: "dark", label: "Dark" }]} />);
    expect(screen.getByRole("combobox", { name: "Theme" })).toHaveTextContent("Match system");
    await expectAccessible();
  });

  it("toggles a checkbox and a switch from their labels", async () => {
    const user = userEvent.setup();
    render(
      <>
        <CheckboxField label="Whole file" />
        <SwitchField label="Keep sharing when TiDani closes" description="Your workspace can still use these files" />
      </>,
    );
    await user.click(screen.getByText("Whole file"));
    expect(screen.getByRole("checkbox", { name: "Whole file" })).toBeChecked();
    const toggle = screen.getByRole("switch", { name: "Keep sharing when TiDani closes" });
    expect(toggle).toHaveAccessibleDescription("Your workspace can still use these files");
    await user.click(toggle);
    expect(toggle).toBeChecked();
    await expectAccessible();
  });
});

describe("display", () => {
  it("spells out a status instead of relying on colour", () => {
    render(<Status tone="warn">Stepped away</Status>);
    expect(screen.getByText("Stepped away")).toBeVisible();
  });

  it("takes initials from first and last names", () => {
    expect(initials("Priya Nair")).toBe("PN");
    expect(initials("  ana  maría  ruiz ")).toBe("AR");
    expect(initials("Marco")).toBe("M");
    expect(initials("")).toBe("");
  });

  it("keeps avatars out of the accessibility tree", () => {
    const { container } = render(<Avatar name="Tom Okafor" />);
    expect(container.firstElementChild).toHaveAttribute("aria-hidden", "true");
  });

  it("gives an empty state a heading", async () => {
    render(<EmptyState title="Nothing shared yet" action={<Button>Add folder</Button>}>Add a folder to let your workspace ask about it.</EmptyState>);
    expect(screen.getByRole("heading", { name: "Nothing shared yet" })).toBeInTheDocument();
    await expectAccessible();
  });

  it("builds a table with column headers", async () => {
    render(
      <Table>
        <thead><tr><Th>Computer</Th><Th>Status</Th></tr></thead>
        <tbody><tr><Td>finance-laptop</Td><Td>Sharing</Td></tr></tbody>
      </Table>,
    );
    expect(screen.getAllByRole("columnheader")).toHaveLength(2);
    await expectAccessible();
  });
});

describe("overlays", () => {
  it("opens a titled dialog and moves focus into it", async () => {
    const user = userEvent.setup();
    render(
      <Dialog>
        <DialogTrigger asChild><Button>Add team</Button></DialogTrigger>
        <DialogContent title="Create a team" description="A team can't be moved later." footer={<Button>Create team</Button>} />
      </Dialog>,
    );
    await user.click(screen.getByRole("button", { name: "Add team" }));
    const dialog = screen.getByRole("dialog", { name: "Create a team" });
    expect(dialog).toHaveAccessibleDescription("A team can't be moved later.");
    expect(dialog).toContainElement(document.activeElement as HTMLElement);
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("switches tabs from the keyboard", async () => {
    const user = userEvent.setup();
    render(
      <Tabs defaultValue="people">
        <TabsList aria-label="Workspace">
          <TabsTrigger value="people">People</TabsTrigger>
          <TabsTrigger value="computers">Computers</TabsTrigger>
        </TabsList>
        <TabsContent value="people">People panel</TabsContent>
        <TabsContent value="computers">Computers panel</TabsContent>
      </Tabs>,
    );
    await user.click(screen.getByRole("tab", { name: "People" }));
    await user.keyboard("{ArrowRight}");
    expect(screen.getByRole("tab", { name: "Computers" })).toHaveAttribute("aria-selected", "true");
    expect(screen.getByText("Computers panel")).toBeVisible();
    await expectAccessible();
  });
});

describe("chat", () => {
  it("shows a citation as plain text until its source is known", () => {
    const { rerender } = render(<Citation n={1} />);
    expect(screen.queryByRole("link")).not.toBeInTheDocument();
    rerender(<Citation n={1} href="#source-1" />);
    expect(screen.getByRole("link", { name: "Source 1" })).toHaveAttribute("href", "#source-1");
  });

  it("shows where a source came from", () => {
    render(<SourceCard n={2} path="/Users/ana/Reports/q3.pdf" computer="finance-laptop" />);
    expect(screen.getByText("/Users/ana/Reports/q3.pdf")).toBeVisible();
    expect(screen.getByText("finance-laptop")).toBeVisible();
  });
});

describe("Mark", () => {
  it.each([
    ["regular", markPlum],
    ["small", markSmallPlum],
  ] as const)("draws the %s mark as the brand files do", (version, svg) => {
    const g = MARK[version];
    expect(svg).toContain(`d="M${String(g.x1)} ${String(g.top)}H${String(g.x2)}M24 ${String(g.top)}V${String(g.bottom)}"`);
    expect(svg).toContain(`stroke-width="${String(g.stroke)}"`);
    expect(svg).toContain(`r="${String(g.r)}"`);
  });

  it("is decorative unless given a name", () => {
    const { rerender, container } = render(<Mark />);
    expect(container.querySelector("svg")).toHaveAttribute("aria-hidden", "true");
    rerender(<Mark label="TiDani" />);
    expect(screen.getByRole("img", { name: "TiDani" })).toBeInTheDocument();
  });
});
