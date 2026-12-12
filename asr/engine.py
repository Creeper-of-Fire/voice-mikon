"""Qwen3-ASR 识别引擎封装。

模型常驻显存,按热键时零等待。0.6B / 1.7B 两个尺寸可运行时切换
(切换会重新加载模型,耗时几秒)。
"""

from __future__ import annotations

import logging
import threading
import time
from pathlib import Path

import numpy as np

log = logging.getLogger("asr")


class ASRError(Exception):
    """模型加载或推理失败。"""


class ASREngine:
    """封装 Qwen3ASRModel,支持热切换模型规格。"""

    def __init__(self, model_root: str | Path, model_tag: str = "0.6B",
                 language: str | None = None):
        self.model_root = Path(model_root)
        self.model_tag = model_tag
        self.language = language
        self._model = None
        self._lock = threading.Lock()

    # ---------- 模型 ----------

    @property
    def loaded(self) -> bool:
        return self._model is not None

    @property
    def model_id(self) -> str:
        """当前模型的标识:本地权重目录。"""
        return str(self.model_root / f"Qwen3-ASR-{self.model_tag}")

    def load(self, model_tag: str | None = None) -> float:
        """加载模型(可顺便切换规格),返回耗时秒数。

        只认本地权重目录,**绝不静默联网下载**:目录不在就把原因和
        出路说清楚,由用户(或他的 AI 助手)决定下载权重还是走网络后端。
        """
        tag = model_tag or self.model_tag
        local = self.model_root / f"Qwen3-ASR-{tag}"
        # ⚠ 先查权重目录再 import torch —— 权重缺失是最常见的原因，
        # 不该被"torch / qwen_asr 没装"这种环境问题盖住（错误文案要指向真正的原因）。
        if not local.is_dir():
            raise ASRError(
                f"本地权重缺失:{local} 不存在\n"
                "本地后端不会联网下载 —— 请二选一:\n"
                f"  1) 下载权重后,在 data/config.json 的 model_root 里配好"
                f"权重根目录(其下应有 Qwen3-ASR-{tag}/ 子目录),国内可用 ModelScope:\n"
                f"     modelscope download --model Qwen/Qwen3-ASR-{tag} --local_dir \"{local}\"\n"
                "  2) 或把后端切成 minimax 网络接口(不需要本地权重,音频会出本机)")
        model_id = str(local)

        import torch
        from qwen_asr import Qwen3ASRModel

        log.info("加载模型 %s ...", model_id)
        t0 = time.time()
        try:
            model = Qwen3ASRModel.from_pretrained(
                model_id,
                dtype=torch.bfloat16 if torch.cuda.is_available() else torch.float32,
                device_map="cuda:0" if torch.cuda.is_available() else "cpu",
                max_inference_batch_size=4,
                max_new_tokens=1024,
            )
        except Exception as e:
            raise ASRError(f"模型加载失败: {e}") from e

        with self._lock:
            self._model = model
            self.model_tag = tag
        elapsed = time.time() - t0
        log.info("模型加载完成,耗时 %.1fs", elapsed)
        return elapsed

    def switch_model(self, model_tag: str) -> float:
        """切换模型规格(重新加载)。"""
        if model_tag not in ("0.6B", "1.7B"):
            raise ASRError(f"不支持的模型规格: {model_tag}")
        return self.load(model_tag)

    def unload(self) -> None:
        """卸载模型,**把显存还给系统**。

        ``del self._model`` 只是让 Python 的引用计数归零;
        ``torch.cuda.empty_cache()`` 才是真的把缓存块还给驱动
        (否则显存占用数字不会立刻降下来)。
        """
        with self._lock:
            model = self._model
            self._model = None
        del model
        try:
            import torch

            if torch.cuda.is_available():
                torch.cuda.empty_cache()
        except Exception as e:
            # 释放缓存失败不影响功能(模型引用已经断了)
            log.debug("释放显存缓存失败: %s", e)

    # ---------- 推理 ----------

    def transcribe(self, audio: np.ndarray, sample_rate: int = 16000,
                   language: str | None = None,
                   context: str | None = None) -> str:
        """识别音频,返回文本。

        ``sample_rate`` 是**传入音频的实际采样率**(设备原生率,通常是 48 kHz)。
        重采样到 16 kHz 由 ``qwen_asr`` 内部用 librosa 完成 —— 与官方评测
        路径完全一致,不要在外面自己降采样(线性插值没有抗混叠滤波)。

        注意两件事:
        1. qwen_asr 的音频输入必须是 (np.ndarray, sr) 元组或文件路径,
           传裸 ndarray 会报 Unsupported audio input type。
        2. **必须是浮点音频** —— qwen_asr 内部用 librosa 重采样,而 librosa
           只接受浮点。传 int16 会报
           ``ParameterError: Audio data must be floating-point``。
           所以这里把 int16 转成 [-1, 1] 的 float32 再交出去。

        ``context`` 是热词提示串(官方 Context Biasing 格式,如
        ``"Vocabulary: a, b, c."``),由调用方拼好传进来;``None`` 表示不用热词。
        """
        if len(audio) == 0:
            return ""
        if self._model is None:
            raise ASRError("模型尚未加载")

        wav = self._to_float32(audio)
        lang = language if language is not None else self.language
        t0 = time.time()
        try:
            results = self._model.transcribe(audio=(wav, sample_rate),
                                              language=lang, context=context or "")
        except Exception as e:
            raise ASRError(f"识别失败: {e}") from e

        text = results[0].text if results else ""
        dur = len(audio) / sample_rate
        log.info("识别完成 %.1fs 音频 / %.1fs 耗时: %s", dur, time.time() - t0, text)
        return text

    @staticmethod
    def _to_float32(audio: np.ndarray) -> np.ndarray:
        """int16 → [-1, 1] float32;已经是浮点就原样返回。"""
        if np.issubdtype(audio.dtype, np.floating):
            return audio
        return audio.astype(np.float32) / 32768.0

    def transcribe_file(self, path: str | Path, language: str | None = None) -> str:
        """识别音频文件。"""
        if self._model is None:
            raise ASRError("模型尚未加载")
        t0 = time.time()
        results = self._model.transcribe(audio=str(path), language=language)
        text = results[0].text if results else ""
        log.info("识别完成 %s / %.1fs 耗时: %s", path, time.time() - t0, text)
        return text
