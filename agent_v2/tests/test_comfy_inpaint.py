"""Inpainting templates use a separate, full-resolution PNG mask."""
import json
from pathlib import Path

from PIL import Image
import pytest

from offloadmq_agent.comfy_workflows import validate_graph
from offloadmq_agent.exec.imggen import workflow
from offloadmq_core.comfy_autowire import guess_params_ex

TEMPLATE = Path(__file__).resolve().parents[1] / "workflows" / "krea2-turbo-inpainting"


def test_mask_links_and_autowiring() -> None:
    graph = json.loads((TEMPLATE / "img2img.json").read_text())
    validate_graph(graph)
    params, _ = guess_params_ex(graph, "img2img")
    assert params["input_image"] == [["1", "image"]]
    assert params["input_mask"] == [["13", "image"]]

    graph["8"]["inputs"]["mask"] = ["1", 1]
    validate_graph(graph)  # LoadImage's second output is also a MASK.
    graph["8"]["inputs"]["mask"] = ["1", 0]
    with pytest.raises(ValueError, match="does not output MASK"):
        validate_graph(graph)


def test_mask_assets_are_validated_before_upload(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    source = tmp_path / "source.png"
    mask = tmp_path / "mask.png"
    Image.new("RGB", (33, 25)).save(source)
    Image.new("L", (32, 25), 255).save(mask)
    uploads = []

    def upload(path: Path) -> str:
        uploads.append(path)
        return f"uploaded-{path.name}"

    monkeypatch.setattr(workflow, "upload_image", upload)
    payload = {"input_image": source.name, "input_mask": mask.name}
    with pytest.raises(ValueError, match="same dimensions"):
        workflow.build_injection_values(payload, "img2img", tmp_path)
    assert not uploads

    Image.new("L", (33, 25)).save(mask)
    with pytest.raises(ValueError, match="no painted pixels"):
        workflow.build_injection_values(payload, "img2img", tmp_path)
    assert not uploads

    Image.new("L", (33, 25), 255).save(mask)
    values = workflow.build_injection_values(payload, "img2img", tmp_path)
    mapping = json.loads((TEMPLATE / "img2img.params.json").read_text())
    graph = json.loads((TEMPLATE / "img2img.json").read_text())
    injected = workflow.inject_params(graph, mapping, values)
    assert injected["1"]["inputs"]["image"] == "uploaded-source.png"
    assert injected["13"]["inputs"]["image"] == "uploaded-mask.png"
    assert injected["11"]["inputs"]["mask"] == ["13", 0]
