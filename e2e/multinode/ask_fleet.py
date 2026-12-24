"""ask_fleet.py [member]: ask a list of questions, each with follow-ups in the same conversation,
as one of the members join_register.py made, over the socket the app uses. Prints which computers
each answer cited and how long it took; the routing card (Workspace → Computers) holds the
shadow tally. The laptop is not in state: a cited node that is not named here is it."""
import asyncio
import json
import sys

from fleet import Api, ask

# (topic, expected node, first question, follow-ups)
QUESTIONS = [
    ("lifestyle", "lifestyle-a", "What is the difference between casing and base moulding?", ["Which one goes around a door?", "Do I need to paint them the same colour?"]),
    ("lifestyle", "lifestyle-a", "Are all guitar capos the same?", ["Which type is best for a beginner?", "Does a capo change how the guitar sounds?"]),
    ("recreation", "recreation-a", "Are enchantment creatures considered enchanted?", ["So can an Aura be attached to one?"]),
    ("recreation", "recreation-a", "Are Gotham and Titans in the same universe?", ["Does that mean the characters can cross over?"]),
    ("science", "science-a", "Do professors have to do research?", ["Is that different at a teaching college?"]),
    ("science", "science-a", "How many unpaired electrons are in the Fe2+ ion?", ["Does that make it paramagnetic?", "What about Fe3+?"]),
    ("technology", "technology-a", "What happens when you delete a message in a group chat?", ["Do the other people still see it?"]),
    ("technology", "technology-a", "Where are Flatpak apps installed?", ["How do I remove one completely?"]),
    ("https", "extra-a", "Are HTTPS sites safe on public wifi?", ["Can the wifi owner still see which sites I visit?"]),
    ("https", "extra-a", "Are all HTTPS sites legitimate?", ["How can I tell a phishing site that has a lock icon?"]),
    ("language", "bravo-a", "What is the major difference between use and misuse?", ["Is disuse a third meaning?"]),
    ("language", "bravo-a", "What is the difference between American Indian and Indian American?", ["Which term is preferred?"]),
    ("cse127", "laptop", "What is a stack buffer overflow?", ["How do stack canaries stop that?", "Can an attacker get around a canary?"]),
    ("cse127", "laptop", "What does the same-origin policy protect?", ["How does CSRF get around it?", "What stops CSRF?"]),
]


async def main() -> None:
    a = Api()
    who = sys.argv[1] if len(sys.argv) > 1 else "member-a-1"
    only = set(sys.argv[2:])
    names = {v["node_id"]: k for k, v in a.s["nodes"].items()}
    rows = []
    for topic, want, first, followups in QUESTIONS:
        if only and topic not in only:
            continue
        cid = None
        for i, prompt in enumerate([first, *followups]):
            r = await ask(a.token(who), prompt, **({"conversation_id": cid} if cid else {}))
            cid = (r.done or {}).get("conversation_id") or cid
            cited = sorted({names.get(s.get("node_id"), "laptop?") for s in (r.done or {}).get("sources", [])})
            row = {"topic": topic, "turn": i, "want": want, "cited": cited, "ttft": r.ttft, "total": round(r.total, 1),
                   "ok": r.done is not None, "error": r.error, "prompt": prompt, "answer": r.text[:160]}
            rows.append(row)
            print(f"{topic:10} t{i} want={want:13} cited={','.join(cited) or '-':45} {r.total:5.1f}s {'ok' if r.done else 'FAIL ' + str(r.error)}", flush=True)
            print(f"           Q: {prompt}\n           A: {r.text[:140].strip()}", flush=True)
    json.dump(rows, open("ask_fleet_results.json", "w"), indent=1)


asyncio.run(main())
