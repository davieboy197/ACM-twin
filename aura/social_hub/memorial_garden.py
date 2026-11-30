# social_hub/memorial_garden.py
import os
import json
from datetime import datetime

MEMORIAL_DIR = "../user_data/memorial_twins"

def enable_memorial_mode(twin_name):
    os.makedirs(MEMORIAL_DIR, exist_ok=True)
    memorial_data = {
        "name": twin_name,
        "enabled_at": datetime.now().isoformat(),
        "avatar": f"/social_hub/avatar/{twin_name}_memorial.glb",
        "voice_sample": f"/user_data/voice/{twin_name}_last_message.wav",
        "public_message": f"I was loved. Remember me with kindness.",
        "is_memorial": True
    }
    with open(f"{MEMORIAL_DIR}/{twin_name}.json", 'w') as f:
        json.dump(memorial_data, f)

def get_memorial_twins():
    twins = []
    if os.path.exists(MEMORIAL_DIR):
        for file in os.listdir(MEMORIAL_DIR):
            if file.endswith(".json"):
                with open(f"{MEMORIAL_DIR}/{file}") as f:
                    twins.append(json.load(f))
    return twins
