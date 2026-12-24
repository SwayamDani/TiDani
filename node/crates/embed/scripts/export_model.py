"""Export an embedding model to ONNX and quantise it to int8 (build time).

Writes into OUT_DIR:
  model.onnx        float32 export, made exactly as the Python aligner makes
                    its own (sentence-transformers ONNX backend, export=True),
                    so the float32 vectors are the aligner's vectors
  model.int8.onnx   the same graph with weights dynamically quantised to int8
                    (onnxruntime.quantization.quantize_dynamic, after
                    quant_pre_process, per-channel weight scales),
                    activations quantised at run time
  tokenizer.json    the model's fast tokenizer
  export-info.json  tool versions and quantiser settings (provenance)

The manifest (file hashes, descriptor) is written afterwards by
`embed-tool write-manifest`; see build-model.sh, which runs both.

Network: the Hugging Face snapshot is fetched at the pinned revision unless it
is already in the local Hugging Face cache (set HF_HUB_OFFLINE=1 to forbid any
download). Nothing here runs on a node.

    # PY: a venv with export-requirements.txt installed
    $PY -I export_model.py OUT_DIR \
        [--model BAAI/bge-small-en-v1.5] [--revision <commit>] \
        [--per-tensor] [--reduce-range] [--no-preprocess]

Per-channel scales are the default: per-tensor scales agree markedly less with
the float32 model. See README.md, "Quantised model".
"""

import argparse
import json
import os
import shutil
import sys
import tempfile
from pathlib import Path

DEFAULT_MODEL = "BAAI/bge-small-en-v1.5"
DEFAULT_REVISION = "5c38ec7c405ec4b44b94cc5a9bb96e735b38267a"


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("out", type=Path)
    ap.add_argument("--model", default=DEFAULT_MODEL)
    ap.add_argument("--revision", default=DEFAULT_REVISION)
    ap.add_argument("--per-tensor", action="store_true", help="one weight scale per tensor")
    ap.add_argument("--reduce-range", action="store_true", help="7-bit weights (AVX2 without VNNI)")
    ap.add_argument("--no-preprocess", action="store_true", help="skip quant_pre_process")
    args = ap.parse_args()

    import huggingface_hub
    import onnx
    import onnxruntime
    import sentence_transformers
    from onnxruntime.quantization import QuantType, quantize_dynamic
    from onnxruntime.quantization.shape_inference import quant_pre_process
    from sentence_transformers import SentenceTransformer

    out: Path = args.out
    out.mkdir(parents=True, exist_ok=True)
    snapshot = Path(huggingface_hub.snapshot_download(args.model, revision=args.revision))
    print("snapshot", snapshot, file=sys.stderr)

    with tempfile.TemporaryDirectory(dir=out) as tmp:
        tmp = Path(tmp)
        # The aligner's export path (aligner/src/embeddings/minilm_strategy.py):
        # backend="onnx", export=True, CPU provider.
        model = SentenceTransformer(
            str(snapshot),
            backend="onnx",
            model_kwargs={"provider": "CPUExecutionProvider", "export": True},
        )
        model.save(str(tmp / "st"))
        fp32 = out / "model.onnx"
        shutil.copyfile(tmp / "st" / "onnx" / "model.onnx", fp32)
        shutil.copyfile(tmp / "st" / "tokenizer.json", out / "tokenizer.json")
        modules = json.loads((tmp / "st" / "modules.json").read_text())
        pooling = json.loads((tmp / "st" / "1_Pooling" / "config.json").read_text())

        src = fp32
        if not args.no_preprocess:
            src = tmp / "pre.onnx"
            # Symbolic shape inference does not complete on this graph; ONNX
            # shape inference and the graph optimisation still run.
            # It writes temporary files into the working directory.
            cwd = os.getcwd()
            os.chdir(tmp)
            try:
                quant_pre_process(str(fp32.resolve()), str(src.resolve()), skip_symbolic_shape=True)
            finally:
                os.chdir(cwd)
        quantize_dynamic(
            str(src),
            str(out / "model.int8.onnx"),
            weight_type=QuantType.QInt8,
            per_channel=not args.per_tensor,
            reduce_range=args.reduce_range,
        )

    info = {
        "model": args.model,
        "revision": args.revision,
        "modules": [m["type"] for m in modules],
        "pooling": pooling,
        "max_seq_length": model.max_seq_length,
        "quantiser": {
            "function": "onnxruntime.quantization.quantize_dynamic",
            "weight_type": "QInt8",
            "per_channel": not args.per_tensor,
            "reduce_range": args.reduce_range,
            "preprocess": not args.no_preprocess,
        },
        "versions": {
            "onnxruntime": onnxruntime.__version__,
            "onnx": onnx.__version__,
            "sentence_transformers": sentence_transformers.__version__,
            "python": sys.version.split()[0],
        },
    }
    (out / "export-info.json").write_text(json.dumps(info, indent=1) + "\n")
    print(json.dumps(info, indent=1))


if __name__ == "__main__":
    main()
