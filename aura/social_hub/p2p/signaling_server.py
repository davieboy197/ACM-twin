# social_hub/p2p/signaling_server.py
import asyncio
import websockets
import json
import uuid
from datetime import datetime, timedelta

ROOMS = {}
PEERS = {}

async def signaling_handler(websocket, path):
    peer_id = str(uuid.uuid4())
    PEERS[peer_id] = websocket
    print(f"🔌 New twin connected: {peer_id}")
    
    try:
        async for message in websocket:
            data = json.loads(message)
            
            if data["type"] == "join_room":
                room_id = data["room"]
                if room_id not in ROOMS:
                    ROOMS[room_id] = {"peers": [], "created": datetime.now()}
                ROOMS[room_id]["peers"].append(peer_id)
                await websocket.send(json.dumps({"type": "joined", "room": room_id}))
                
            elif data["type"] in ["offer", "answer", "ice_candidate"]:
                room_id = data["room"]
                if room_id in ROOMS:
                    peers = ROOMS[room_id]["peers"]
                    for p_id in peers:
                        if p_id != peer_id and p_id in PEERS:
                            try:
                                await PEERS[p_id].send(json.dumps(data))
                            except:
                                pass
            
    except Exception as e:
        print(f"⚠️ Twin {peer_id} disconnected: {e}")
    finally:
        if peer_id in PEERS:
            del PEERS[peer_id]
        for room_id, room in list(ROOMS.items()):
            if peer_id in room["peers"]:
                room["peers"].remove(peer_id)
            if datetime.now() - room["created"] > timedelta(minutes=5):
                del ROOMS[room_id]

async def cleanup_loop():
    while True:
        await asyncio.sleep(60)
        now = datetime.now()
        for room_id in list(ROOMS.keys()):
            if now - ROOMS[room_id]["created"] > timedelta(minutes=5):
                del ROOMS[room_id]

if __name__ == "__main__":
    start_server = websockets.serve(signaling_handler, "0.0.0.0", 8443)
    print("📡 WebRTC Signaling Server running on ws://aura.local:8443")
    asyncio.get_event_loop().run_until_complete(asyncio.gather(start_server, cleanup_loop()))
    asyncio.get_event_loop().run_forever()
