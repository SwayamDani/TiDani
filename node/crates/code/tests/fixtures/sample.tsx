import React from "react";

export interface Props { title: string }

export function Header({ title }: Props) {
  return <h1>{title}</h1>;
}

export const Footer = () => <footer>done</footer>;

export class Page extends React.Component<Props> {
  render() { return <div>{this.props.title}</div>; }
}
