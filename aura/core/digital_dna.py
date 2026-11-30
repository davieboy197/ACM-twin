# core/digital_dna.py
import json
import os
import time
from datetime import datetime

class DigitalDNA:
    def __init__(self):
        self.path = "user_data/digital_dna.json"
        self.dna = self.load()
    
    def load(self):
        if os.path.exists(self.path):
            return json.load(open(self.path))
        return {
            "name": "You",
            "core_values": [],
            "current_goal": "be present",
            "baseline_hr": {},
            "speech_patterns": [],
            "voice_model": None,
            "mode": "active",
            "last_updated": time.time()
        }
    
    def update_from_context(self, ctx):
        hour = str(datetime.now().hour)
        if "heart_rate" in ctx:
            hr = ctx["heart_rate"]
            self.dna["baseline_hr"][hour] = self.dna["baseline_hr"].get(hour, hr) * 0.7 + hr * 0.3
        
        self.dna["last_context"] = ctx
        self.dna["last_updated"] = time.time()
        self.save()
    
    def save(self):
        with open(self.path, 'w') as f:
            json.dump(self.dna, f, indent=2)
