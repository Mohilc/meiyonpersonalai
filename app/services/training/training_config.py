"""Training configuration and hyperparameter specifications for Unsloth AI fine-tuning."""
from pathlib import Path
from dataclasses import dataclass, field
from typing import List, Dict, Any

BASE_DIR = Path(__file__).resolve().parent.parent.parent.parent
DATA_DIR = BASE_DIR / "data"
TRAINING_DIR = DATA_DIR / "training"
TRAINING_DIR.mkdir(parents=True, exist_ok=True)

# Recommended Base Models for Unsloth Fine-Tuning
SUPPORTED_BASE_MODELS = {
    "llama-3.2-3b": "unsloth/Llama-3.2-3B-Instruct",
    "llama-3.2-1b": "unsloth/Llama-3.2-1B-Instruct",
    "llama-3.1-8b": "unsloth/meta-llama-3.1-8b-instruct-bnb-4bit",
    "mistral-7b": "unsloth/mistral-7b-instruct-v0.3-bnb-4bit",
    "qwen-2.5-7b": "unsloth/Qwen2.5-7B-Instruct-bnb-4bit"
}

DEFAULT_BASE_MODEL = "unsloth/Llama-3.2-3B-Instruct"


@dataclass
class UnslothTrainingConfig:
    """Hyperparameters and configuration for fine-tuning Meiyon with Unsloth."""
    # Model parameters
    base_model_name: str = DEFAULT_BASE_MODEL
    max_seq_length: int = 2048
    dtype: str = "None"  # None for auto-detection (Float16 / Bfloat16)
    load_in_4bit: bool = True  # 4-bit QLoRA reduces VRAM by up to 70%

    # LoRA Adapter parameters
    lora_r: int = 16
    lora_alpha: int = 16
    lora_dropout: float = 0.0  # Unsloth optimized fast-path for 0 dropout
    bias: str = "none"
    use_gradient_checkpointing: str = "unsloth"  # 60% less VRAM
    random_state: int = 3407
    target_modules: List[str] = field(default_factory=lambda: [
        "q_proj", "k_proj", "v_proj", "o_proj",
        "gate_proj", "up_proj", "down_proj"
    ])

    # SFT Trainer parameters (anti-overfitting regularization & validation early stopping)
    per_device_train_batch_size: int = 2
    gradient_accumulation_steps: int = 4
    num_train_epochs: int = 3
    warmup_ratio: float = 0.12
    warmup_steps: int = 4
    max_steps: int = 25
    learning_rate: float = 1e-4
    logging_steps: int = 5
    eval_steps: int = 5
    eval_split_ratio: float = 0.15
    optim: str = "adamw_8bit"
    weight_decay: float = 0.05
    lr_scheduler_type: str = "cosine"
    neftune_noise_alpha: float = 7.0  # Strong regularization against verbatim memorization
    train_on_responses_only: bool = True  # Mask system/user turns so loss trains on outputs only
    load_best_model_at_end: bool = True
    save_total_limit: int = 2
    seed: int = 3407
    output_dir: str = "outputs"

    # Export formats
    export_gguf_quantization: str = "q4_k_m"  # Recommended for fast CPU/Ollama inference
    hub_model_id: str = "mohilc/meiyon-llama-3.2-3b"

    def to_dict(self) -> Dict[str, Any]:
        """Converts configuration to dictionary."""
        return {
            "base_model_name": self.base_model_name,
            "max_seq_length": self.max_seq_length,
            "load_in_4bit": self.load_in_4bit,
            "lora_r": self.lora_r,
            "lora_alpha": self.lora_alpha,
            "target_modules": self.target_modules,
            "learning_rate": self.learning_rate,
            "lr_scheduler_type": self.lr_scheduler_type,
            "weight_decay": self.weight_decay,
            "num_train_epochs": self.num_train_epochs,
            "neftune_noise_alpha": self.neftune_noise_alpha,
            "train_on_responses_only": self.train_on_responses_only,
            "load_best_model_at_end": self.load_best_model_at_end,
            "eval_split_ratio": self.eval_split_ratio,
            "max_steps": self.max_steps,
            "batch_size": self.per_device_train_batch_size,
            "gradient_accumulation_steps": self.gradient_accumulation_steps,
            "export_gguf_quantization": self.export_gguf_quantization,
            "hub_model_id": self.hub_model_id
        }


@dataclass
class RLTrainingConfig:
    """Hyperparameters for Unsloth + TRL Reinforcement Learning (GRPO / DPO)."""
    method: str = "grpo"  # "grpo" (Group Relative Policy Optimization) or "dpo"
    base_model_name: str = DEFAULT_BASE_MODEL
    max_seq_length: int = 2048
    max_prompt_length: int = 512
    max_completion_length: int = 384
    load_in_4bit: bool = True
    lora_r: int = 16
    lora_alpha: int = 16
    beta: float = 0.08             # KL penalty preventing policy drift/collapse
    num_generations: int = 4       # GRPO rollouts sampled per prompt
    learning_rate: float = 5e-6
    per_device_train_batch_size: int = 1
    gradient_accumulation_steps: int = 4
    max_steps: int = 80
    warmup_ratio: float = 0.1
    weight_decay: float = 0.02
    optim: str = "adamw_8bit"
    seed: int = 3407
    output_dir: str = "outputs/meiyon_rl"

    def to_dict(self) -> Dict[str, Any]:
        return {
            "method": self.method,
            "base_model_name": self.base_model_name,
            "beta": self.beta,
            "num_generations": self.num_generations,
            "learning_rate": self.learning_rate,
            "max_steps": self.max_steps,
            "max_prompt_length": self.max_prompt_length,
            "max_completion_length": self.max_completion_length,
            "output_dir": self.output_dir,
        }
