# core/context_engine.py
from datetime import datetime
from ollama import chat

def suggest_action(context, dna):
    location = context.get("location", "unknown")
    stress = "high" if context.get("heart_rate", 70) > 90 else "low"
    time_str = datetime.now().strftime("%A %H:%M")
    
    prompt = f"""
You are {dna['name']}'s wise AURA twin. Give ONE real-world suggestion.

Context:
- Location: {location}
- Time: {time_str}
- Stress: {stress}
- Goal: "{dna['current_goal']}"
- Values: {', '.join(dna.get('core_values', ['kindness']))}

Rules:
- If near_pharmacy → suggest prescription refill
- If evening + social_app → suggest calling loved one
- If high stress → suggest breathwork or walk
- If driving → suggest safe action

Be brief. Start with "{dna['name']}, ".
    """
    
    response = chat(
        model='llama3:8b-instruct-q4_K_M',
        messages=[{'role': 'user', 'content': prompt}],
        options={'temperature': 0.5}
    )
    return response['message']['content']
