import os
import sys
import time
import math
import shutil
import subprocess
import numpy as np
import torch
import torch.nn as nn
import torch.nn.functional as F

ROOT = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(ROOT, "Practical-RIFE"))
sys.path.insert(0, os.path.join(ROOT, "weights", "rife425_lite"))

import train_log.IFNet_HDv3 as ifnet_mod


def gather_bilinear_warp(img: torch.Tensor, flow: torch.Tensor) -> torch.Tensor:
    """
    Exact TFLite/NPU-friendly replacement for:
      F.grid_sample(img, grid, mode='bilinear', padding_mode='border', align_corners=True)
    where flow is in pixel units (dx, dy) and img is [1, C, H, W].
    """
    _, c, h, w = img.shape
    ys = torch.arange(h, dtype=flow.dtype, device=flow.device).view(1, h, 1).expand(1, h, w)
    xs = torch.arange(w, dtype=flow.dtype, device=flow.device).view(1, 1, w).expand(1, h, w)

    x = (xs + flow[:, 0, :, :]).clamp(0.0, float(w - 1))
    y = (ys + flow[:, 1, :, :]).clamp(0.0, float(h - 1))

    x0 = torch.floor(x)
    y0 = torch.floor(y)
    x1 = (x0 + 1.0).clamp(0.0, float(w - 1))
    y1 = (y0 + 1.0).clamp(0.0, float(h - 1))

    wx1 = (x - x0).unsqueeze(1)
    wy1 = (y - y0).unsqueeze(1)
    wx0 = 1.0 - wx1
    wy0 = 1.0 - wy1

    ix0 = x0.to(torch.int64)
    iy0 = y0.to(torch.int64)
    ix1 = x1.to(torch.int64)
    iy1 = y1.to(torch.int64)

    flat = img.reshape(c, h * w)
    idx00 = (iy0 * w + ix0).reshape(1, h * w).expand(c, h * w)
    idx01 = (iy0 * w + ix1).reshape(1, h * w).expand(c, h * w)
    idx10 = (iy1 * w + ix0).reshape(1, h * w).expand(c, h * w)
    idx11 = (iy1 * w + ix1).reshape(1, h * w).expand(c, h * w)

    v00 = torch.gather(flat, 1, idx00).reshape(1, c, h, w)
    v01 = torch.gather(flat, 1, idx01).reshape(1, c, h, w)
    v10 = torch.gather(flat, 1, idx10).reshape(1, c, h, w)
    v11 = torch.gather(flat, 1, idx11).reshape(1, c, h, w)

    return v00 * (wx0 * wy0) + v01 * (wx1 * wy0) + v10 * (wx0 * wy1) + v11 * (wx1 * wy1)


class RifeLiteExport(nn.Module):
    def __init__(self, flownet: nn.Module, height: int, width: int, use_gather_warp: bool = True):
        super().__init__()
        self.flownet = flownet
        self.height = height
        self.width = width
        self.use_gather_warp = use_gather_warp
        self.scale_list = [32, 16, 8, 4, 1]

    def _run_block(self, blk, x, flow, scale):
        h, w = self.height, self.width
        sh = max(4, (h // scale) // 4 * 4) if scale > 1 else h
        sw = max(4, (w // scale) // 4 * 4) if scale > 1 else w
        if scale > 1:
            x = F.interpolate(x, size=(sh, sw), mode="bilinear", align_corners=False)
            if flow is not None:
                flow = F.interpolate(flow, size=(sh, sw), mode="bilinear", align_corners=False) * (1.0 / scale)
                x = torch.cat((x, flow), 1)
        elif flow is not None:
            x = torch.cat((x, flow), 1)

        feat = blk.conv0(x)
        feat = blk.convblock(feat)
        tmp = blk.lastconv(feat)
        if scale > 1:
            tmp = F.interpolate(tmp, size=(h, w), mode="bilinear", align_corners=False)
        out_flow = tmp[:, :4] * float(scale)
        out_mask = tmp[:, 4:5]
        out_feat = tmp[:, 5:]
        return out_flow, out_mask, out_feat

    def forward(self, img0_nhwc: torch.Tensor, img1_nhwc: torch.Tensor, t: torch.Tensor) -> torch.Tensor:
        img0 = img0_nhwc.permute(0, 3, 1, 2)
        img1 = img1_nhwc.permute(0, 3, 1, 2)
        warp_fn = gather_bilinear_warp if self.use_gather_warp else ifnet_mod.warp

        timestep = t.view(1, 1, 1, 1).expand(1, 1, self.height, self.width)
        f0 = self.flownet.encode(img0)
        f1 = self.flownet.encode(img1)

        warped_img0 = img0
        warped_img1 = img1
        flow = None
        mask = None
        feat = None
        blocks = [
            self.flownet.block0,
            self.flownet.block1,
            self.flownet.block2,
            self.flownet.block3,
            self.flownet.block4,
        ]
        for i in range(5):
            if flow is None:
                flow, mask, feat = self._run_block(
                    blocks[i],
                    torch.cat((img0, img1, f0, f1, timestep), 1),
                    None,
                    self.scale_list[i],
                )
            else:
                wf0 = warp_fn(f0, flow[:, :2])
                wf1 = warp_fn(f1, flow[:, 2:4])
                fd, mask, feat = self._run_block(
                    blocks[i],
                    torch.cat((warped_img0, warped_img1, wf0, wf1, timestep, mask, feat), 1),
                    flow,
                    self.scale_list[i],
                )
                flow = flow + fd
            warped_img0 = warp_fn(img0, flow[:, :2])
            warped_img1 = warp_fn(img1, flow[:, 2:4])

        m = torch.sigmoid(mask)
        out = (warped_img0 * m + warped_img1 * (1.0 - m)).clamp(0.0, 1.0)
        return out.permute(0, 2, 3, 1)


def psnr(a: np.ndarray, b: np.ndarray) -> float:
    mse = float(np.mean((a.astype(np.float64) - b.astype(np.float64)) ** 2))
    if mse < 1e-12:
        return 100.0
    return 10.0 * math.log10(1.0 / mse)


def load_rife_weights() -> nn.Module:
    net = ifnet_mod.IFNet()
    ckpt_path = os.path.join(ROOT, "weights", "rife425_lite", "train_log", "flownet.pkl")
    state = torch.load(ckpt_path, map_location="cpu", weights_only=True)
    cleaned = {k.replace("module.", ""): v for k, v in state.items()}
    missing, unexpected = net.load_state_dict(cleaned, strict=False)
    print(f"Loaded RIFE 4.25.lite weights: missing={len(missing)}, unexpected={len(unexpected)}")
    net.eval()
    return net


def make_test_pair(h: int, w: int):
    rng = np.random.default_rng(42)
    # Smooth structured synthetic scene (gradients + blocks + sharp edges) shifted by 8px
    base = np.zeros((h, w, 3), dtype=np.float32)
    yy, xx = np.mgrid[0:h, 0:w].astype(np.float32)
    base[:, :, 0] = 0.5 + 0.35 * np.sin(xx / 45.0) * np.cos(yy / 35.0)
    base[:, :, 1] = 0.4 + 0.4 * (yy / h)
    base[:, :, 2] = 0.3 + 0.4 * (xx / w)
    # Add moving anime-like sharp shapes
    img0 = base.copy()
    img1 = base.copy()
    img0[h // 3 : h // 3 + 120, w // 3 : w // 3 + 140, :] = [0.92, 0.25, 0.35]
    img1[h // 3 : h // 3 + 120, w // 3 + 8 : w // 3 + 148, :] = [0.92, 0.25, 0.35]
    noise = rng.normal(0.0, 0.02, size=(h, w, 3)).astype(np.float32)
    img0 = np.clip(img0 + noise, 0.0, 1.0)[None, ...]
    img1 = np.clip(img1 + np.roll(noise, 8, axis=1), 0.0, 1.0)[None, ...]
    t = np.array([0.5], dtype=np.float32)
    return img0, img1, t


def convert_one(net: nn.Module, name: str, width: int, height: int):
    print(f"\n=== Converting {name} ({width}x{height}) ===")
    img0_np, img1_np, t_np = make_test_pair(height, width)
    img0_t = torch.from_numpy(img0_np)
    img1_t = torch.from_numpy(img1_np)
    t_t = torch.from_numpy(t_np)

    ref_model = RifeLiteExport(net, height, width, use_gather_warp=False).eval()
    exp_model = RifeLiteExport(net, height, width, use_gather_warp=True).eval()

    with torch.no_grad():
        ref_out = ref_model(img0_t, img1_t, t_t).numpy()
        exp_out = exp_model(img0_t, img1_t, t_t).numpy()
    warp_psnr = psnr(ref_out, exp_out)
    print(f"Gather-warp vs grid_sample PSNR: {warp_psnr:.2f} dB")
    assert warp_psnr > 60.0, f"Gather warp mismatch: {warp_psnr:.2f} dB"

    onnx_raw = os.path.join(ROOT, f"{name}_raw.onnx")
    onnx_sim = os.path.join(ROOT, f"{name}.onnx")
    saved_dir = os.path.join(ROOT, f"saved_model_{name}")
    if os.path.exists(saved_dir):
        shutil.rmtree(saved_dir)

    torch.onnx.export(
        exp_model,
        (img0_t, img1_t, t_t),
        onnx_raw,
        input_names=["img0", "img1", "t"],
        output_names=["out"],
        opset_version=17,
        do_constant_folding=True,
        dynamo=False,
    )
    print(f"Exported ONNX: {onnx_raw} ({os.path.getsize(onnx_raw) / 1e6:.2f} MB)")

    import onnx
    from onnxsim import simplify

    m_onnx = onnx.load(onnx_raw)
    m_sim, check = simplify(m_onnx)
    assert check, "onnxsim verification failed"
    onnx.save(m_sim, onnx_sim)
    print(f"Simplified ONNX: {onnx_sim} ({os.path.getsize(onnx_sim) / 1e6:.2f} MB)")

    # Run onnx2tf keeping NHWC inputs/outputs cleanly
    onnx2tf_exe = os.path.join(os.path.dirname(sys.executable), "onnx2tf.exe")
    cmd = [
        onnx2tf_exe,
        "-i", onnx_sim,
        "-o", saved_dir,
        "-kat", "img0", "img1", "t",
        "-b", "1",
        "-osd",
    ]
    print("Running:", " ".join(cmd))
    res = subprocess.run(cmd, capture_output=True, text=True)
    if res.returncode != 0:
        print(res.stdout[-2000:])
        print(res.stderr[-2000:])
        raise RuntimeError(f"onnx2tf failed for {name}")

    fp16_path = os.path.join(saved_dir, f"{name}_float16.tflite")
    fp32_path = os.path.join(saved_dir, f"{name}_float32.tflite")
    src_tflite = fp16_path if os.path.exists(fp16_path) else fp32_path
    assert os.path.exists(src_tflite), f"No tflite generated in {saved_dir}"

    out_tflite = os.path.join(ROOT, "out", f"{name}.tflite")
    shutil.copy2(src_tflite, out_tflite)
    size_mb = os.path.getsize(out_tflite) / (1024 * 1024)
    print(f"Copied TFLite: {out_tflite} ({size_mb:.2f} MB, from {os.path.basename(src_tflite)})")

    # Verify with tf.lite.Interpreter
    import tensorflow as tf

    interp = tf.lite.Interpreter(model_path=out_tflite, num_threads=4)
    interp.allocate_tensors()
    in_details = interp.get_input_details()
    out_details = interp.get_output_details()
    print("TFLite inputs:")
    for d in in_details:
        print(f"  idx={d['index']} name={d['name']} shape={d['shape'].tolist()} dtype={d['dtype']}")
    print("TFLite outputs:")
    for d in out_details:
        print(f"  idx={d['index']} name={d['name']} shape={d['shape'].tolist()} dtype={d['dtype']}")

    # Match inputs by name or shape
    for d in in_details:
        nm = d["name"].lower()
        sh = tuple(d["shape"].tolist())
        if "img0" in nm:
            interp.set_tensor(d["index"], img0_np)
        elif "img1" in nm:
            interp.set_tensor(d["index"], img1_np)
        elif sh == (1,) or "t" in nm:
            interp.set_tensor(d["index"], t_np)
        else:
            raise RuntimeError(f"Unrecognized input tensor: {d['name']} {sh}")

    t0 = time.perf_counter()
    interp.invoke()
    elapsed_ms = (time.perf_counter() - t0) * 1000.0
    tflite_out = interp.get_tensor(out_details[0]["index"])
    val_psnr = psnr(ref_out, tflite_out)
    print(f"TFLite vs PyTorch PSNR: {val_psnr:.2f} dB | CPU 1-frame time: {elapsed_ms:.1f} ms")
    assert val_psnr >= 35.0, f"PSNR too low: {val_psnr:.2f} dB"

    # Clean intermediate dirs/files to save disk
    shutil.rmtree(saved_dir, ignore_errors=True)
    for f in (onnx_raw, onnx_sim):
        if os.path.exists(f):
            os.remove(f)
    return out_tflite, size_mb, val_psnr, elapsed_ms


def main():
    os.makedirs(os.path.join(ROOT, "out"), exist_ok=True)
    net = load_rife_weights()
    results = []
    for name, w, h in [("rife_lite_540p", 960, 544), ("rife_lite_720p", 1280, 736)]:
        results.append(convert_one(net, name, w, h))
    print("\n=== SUMMARY ===")
    for path, mb, p, ms in results:
        print(f"{os.path.basename(path)}: {mb:.2f} MB, PSNR={p:.2f} dB, CPU={ms:.1f} ms")


if __name__ == "__main__":
    main()
