"""CLI Script to generate and export clean training datasets for Unsloth AI fine-tuning."""
import argparse
import sys
from pathlib import Path

# Add project root to sys.path
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from app.services.training import export_dataset_files, get_dataset_statistics


def main():
    parser = argparse.ArgumentParser(description="Export clean Meiyon training datasets for Unsloth")
    parser.add_argument(
        "--include-live-db",
        action="store_true",
        help="Include sanitized user profile, learned memories, and tasks from local SQLite database"
    )
    args = parser.parse_args()

    print("=" * 65)
    print("🚀 Meiyon AI Dataset Exporter for Unsloth Fine-Tuning")
    print("=" * 65)

    stats = get_dataset_statistics(include_live_db=args.include_live_db)
    print("\n📊 Current Dataset Summary:")
    print(f"  • Total Clean Samples:    {stats['total_samples']}")
    print(f"  • Curated Golden Set:     {stats['curated_samples']}")
    print(f"  • Sanitized DB Records:   {stats['database_samples']}")
    print(f"  • Train / Val Split:      {stats['train_split_count']} / {stats['val_split_count']}")
    print(f"  • Dataset Quality Score:  {stats['quality_score']}/100 (Duplicates: {stats['duplicate_count']})")
    print(f"  • Categories:             {', '.join([f'{k}: {v}' for k, v in stats['categories'].items()])}")
    print(f"  • Recommended Model:      {stats['recommended_base_model']}")

    print("\n📦 Generating export files...")
    results = export_dataset_files(include_live_db=args.include_live_db)

    print("\n✅ Successfully exported:")
    print(f"  1. Alpaca Format:   {results['alpaca']}")
    print(f"  2. ShareGPT Format: {results['sharegpt']}")
    print(f"  3. Llama-3 Format:  {results['llama3']}")
    print(f"  4. Train Split:     {results['train_split']}")
    print(f"  5. Val Split:       {results['val_split']}")
    print("\n💡 Train directly with:")
    print("   python scripts/training/train_unsloth.py --model llama-3.2-3b")
    print("=" * 65)


if __name__ == "__main__":
    main()
