# social_hub/hub.py
import os
import json
from flask import Flask, send_from_directory, request, jsonify
from flask_socketio import SocketIO, emit
from memorial_garden import get_memorial_twins

app = Flask(__name__, static_folder='static')
app.config['SECRET_KEY'] = 'aura_social'
socketio = SocketIO(app, cors_allowed_origins="*")

TWIN_ID = "aura_abc123"
TWIN_NAME = "Alex"
AVATAR_URL = "http://your-aura.local:3000/social_hub/avatar/your_avatar.glb"

@app.route('/')
def hub():
    return send_from_directory('static', 'index.html')

@app.route('/avatar/<path:filename>')
def avatar(filename):
    return send_from_directory('avatar', filename)

@socketio.on('connect_twin')
def handle_connect(data):
    try:
        emit('new_twin', {
            "id": TWIN_ID,
            "avatar_url": AVATAR_URL
        }, broadcast=True)
    except Exception as e:
        print("Connection failed:", e)

@app.route('/social_hub/join', methods=['POST'])
def join_request():
    data = request.json
    if is_user_allowing_social():
        socketio.emit('new_twin', {
            "id": data['requester'],
            "avatar_url": data['avatar_url']
        })
        return jsonify({"status": "joined"})
    else:
        return jsonify({"status": "denied"}), 403

@app.route('/social_hub/memorial')
def memorial_garden():
    return send_from_directory('static', 'memorial.html')

@app.route('/api/memorial_twins')
def api_memorial_twins():
    return jsonify(get_memorial_twins())

def is_user_allowing_social():
    try:
        config = json.load(open("../aura_config.json"))
        return config.get("allow_social_hub", False)
    except:
        return False

if __name__ == '__main__':
    socketio.run(app, host='0.0.0.0', port=5000)
