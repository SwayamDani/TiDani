// The brand's state pictures (brand/illustrations), each drawn for light and dark.

import noChatsDark from "../../../../../brand/illustrations/no-chats-dark.svg";
import noChatsLight from "../../../../../brand/illustrations/no-chats-light.svg";
import noNodesDark from "../../../../../brand/illustrations/no-nodes-dark.svg";
import noNodesLight from "../../../../../brand/illustrations/no-nodes-light.svg";
import offlineDark from "../../../../../brand/illustrations/offline-dark.svg";
import offlineLight from "../../../../../brand/illustrations/offline-light.svg";

const PICTURES = {
  "no-chats": [noChatsLight, noChatsDark],
  "no-nodes": [noNodesLight, noNodesDark],
  offline: [offlineLight, offlineDark],
} as const;

export function Illustration({ name }: { name: keyof typeof PICTURES }) {
  const [light, dark] = PICTURES[name];
  return (
    <>
      <img src={light} alt="" width={160} height={100} className="dark:hidden" />
      <img src={dark} alt="" width={160} height={100} className="hidden dark:block" />
    </>
  );
}
