"""Build the tiny fixed model vendored in testdata/tiny (RFC 0002 §4).

`cargo test` must run offline, without the real model. This script writes a
BERT-shaped toy model with the same inputs and output as the real export, a
WordPiece tokenizer.json, an int8 variant made with the same quantiser as the
real model, and reference vectors computed here in numpy, which the Rust
tests compare against. The output is committed; rerun only to change it:

    # PY: a venv with export-requirements.txt installed
    $PY -I node/crates/embed/scripts/make_test_model.py \
        node/crates/embed/testdata/tiny
    cargo run -p embed --bin embed-tool -- make-projection --seed 7 \
        --in-dims 16 --out-dims 8 --file node/crates/embed/testdata/tiny/reduce-8.bin
    cargo run -p embed --bin embed-tool -- write-manifest \
        --model-dir node/crates/embed/testdata/tiny --id swarm/tiny-test \
        --revision 1 --dims 16 --max-tokens 24 --pooling cls --normalize true \
        --reducer reduce-8.bin

The graph: token embedding + type embedding, then
tanh(X @ W1 + masked_mean(X) @ W2). The masked mean makes the first ([CLS])
position depend on every real token and on none of the padding, so a
padding or mask bug in the Rust batching shows up as a wrong vector.
"""

import json
import sys
from pathlib import Path

import numpy as np
import onnx
from onnx import TensorProto, helper, numpy_helper
from onnxruntime.quantization import QuantType, quantize_dynamic
from tokenizers import Tokenizer, models, normalizers, pre_tokenizers, processors

DIM = 16
MAX_TOKENS = 24

WORDS = [
    "the", "a", "of", "and", "to", "in", "is", "budget", "review", "grew", "by",
    "four", "percent", "quarterly", "node", "index", "vector", "query", "rust",
    "python", "model", "token", "chunk", "embed", "search", "file", "text",
]
SUFFIXES = ["##s", "##ing", "##ed", "##er", "##ly"]
LETTERS = [chr(c) for c in range(ord("a"), ord("z") + 1)]
PIECES = ["##" + c for c in LETTERS]
SPECIAL = ["[PAD]", "[UNK]", "[CLS]", "[SEP]", "[MASK]"]

# Texts whose reference vectors are committed (reference.json).
REFERENCE_TEXTS = [
    "The quarterly budget review",
    "budget grew by four percent",
    "a",
    "",
    "Rust node indexes vector chunks and Python embeds text files quickly",
    "UNKNOWN wörds ✓ and émojis 🚀",
    "search search search search search search search search search search search search search",
    " ".join(["the budget review grew"] * 10),
]


def build_tokenizer() -> Tokenizer:
    vocab = {}
    for tok in SPECIAL + WORDS + SUFFIXES + LETTERS + PIECES + [".", ",", "!", "?"]:
        if tok not in vocab:
            vocab[tok] = len(vocab)
    tok = Tokenizer(models.WordPiece(vocab=vocab, unk_token="[UNK]", max_input_chars_per_word=100))
    tok.normalizer = normalizers.BertNormalizer(
        clean_text=True, handle_chinese_chars=True, strip_accents=None, lowercase=True
    )
    tok.pre_tokenizer = pre_tokenizers.BertPreTokenizer()
    tok.post_processor = processors.TemplateProcessing(
        single="[CLS] $A [SEP]",
        pair="[CLS] $A [SEP] $B:1 [SEP]:1",
        special_tokens=[("[CLS]", vocab["[CLS]"]), ("[SEP]", vocab["[SEP]"])],
    )
    return tok


def build_graph(vocab_size: int, rng: np.random.Generator) -> onnx.ModelProto:
    emb = rng.normal(0, 0.5, (vocab_size, DIM)).astype(np.float32)
    typ = rng.normal(0, 0.1, (2, DIM)).astype(np.float32)
    w1 = rng.normal(0, 0.4, (DIM, DIM)).astype(np.float32)
    w2 = rng.normal(0, 0.4, (DIM, DIM)).astype(np.float32)
    inits = [
        numpy_helper.from_array(emb, "emb"),
        numpy_helper.from_array(typ, "typ"),
        numpy_helper.from_array(w1, "w1"),
        numpy_helper.from_array(w2, "w2"),
        numpy_helper.from_array(np.array([1], dtype=np.int64), "axis1"),
        numpy_helper.from_array(np.array([2], dtype=np.int64), "axis2"),
    ]
    nodes = [
        helper.make_node("Gather", ["emb", "input_ids"], ["e"]),
        helper.make_node("Gather", ["typ", "token_type_ids"], ["t"]),
        helper.make_node("Add", ["e", "t"], ["x"]),
        helper.make_node("Cast", ["attention_mask"], ["mf"], to=TensorProto.FLOAT),
        helper.make_node("Unsqueeze", ["mf", "axis2"], ["m"]),
        helper.make_node("Mul", ["x", "m"], ["xm"]),
        helper.make_node("ReduceSum", ["xm", "axis1"], ["s"], keepdims=1),
        helper.make_node("ReduceSum", ["m", "axis1"], ["c"], keepdims=1),
        helper.make_node("Div", ["s", "c"], ["mean"]),
        helper.make_node("MatMul", ["x", "w1"], ["a"]),
        helper.make_node("MatMul", ["mean", "w2"], ["b"]),
        helper.make_node("Add", ["a", "b"], ["ab"]),
        helper.make_node("Tanh", ["ab"], ["last_hidden_state"]),
    ]
    ints = lambda n: helper.make_tensor_value_info(n, TensorProto.INT64, ["batch", "seq"])  # noqa: E731
    graph = helper.make_graph(
        nodes,
        "tiny_bert_like",
        [ints("input_ids"), ints("attention_mask"), ints("token_type_ids")],
        [helper.make_tensor_value_info("last_hidden_state", TensorProto.FLOAT, ["batch", "seq", DIM])],
        inits,
    )
    model = helper.make_model(graph, opset_imports=[helper.make_opsetid("", 17)], producer_name="swarm-embed-test")
    model.ir_version = 8
    onnx.checker.check_model(model)
    return model, (emb, typ, w1, w2)


def reference(tok: Tokenizer, weights) -> list[dict]:
    emb, typ, w1, w2 = weights
    out = []
    for text in REFERENCE_TEXTS:
        # Truncation as the Rust side does it: content to MAX_TOKENS - 2,
        # then [CLS] ... [SEP].
        content = tok.encode(text, add_special_tokens=False).ids[: MAX_TOKENS - 2]
        vocab = tok.get_vocab()
        ids = np.array([vocab["[CLS]"]] + content + [vocab["[SEP]"]], dtype=np.int64)
        x = emb[ids] + typ[np.zeros_like(ids)]
        mean = x.mean(axis=0, keepdims=True)
        h = np.tanh(x @ w1 + mean @ w2)
        cls = h[0].astype(np.float64)
        cls = cls / np.linalg.norm(cls)
        out.append({"text": text, "ids": [int(i) for i in ids], "cls_normalized": [float(v) for v in cls]})
    return out


def main() -> None:
    out = Path(sys.argv[1])
    out.mkdir(parents=True, exist_ok=True)
    tok = build_tokenizer()
    tok.save(str(out / "tokenizer.json"))
    rng = np.random.default_rng(20261113)
    model, weights = build_graph(tok.get_vocab_size(), rng)
    onnx.save(model, str(out / "model.onnx"))
    quantize_dynamic(str(out / "model.onnx"), str(out / "model.int8.onnx"), weight_type=QuantType.QInt8)
    (out / "reference.json").write_text(json.dumps(reference(tok, weights), indent=1, ensure_ascii=False) + "\n")
    print("wrote", out)


if __name__ == "__main__":
    main()
