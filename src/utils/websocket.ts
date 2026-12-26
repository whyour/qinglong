import intl from 'react-intl-universal';
import { SockMessageType } from './type';

class WebSocketManager {
  private static instance: WebSocketManager | null = null;
  private url: string;
  private socket: WebSocket | null = null;
  private subscriptions: Map<SockMessageType, Set<(p: any) => void>> =
    new Map();
  private options: {
    maxReconnectAttempts: number;
    reconnectInterval: number;
    heartbeatInterval: number;
  };
  private reconnectAttempts = 0;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private heartbeatTimeout: NodeJS.Timeout | null = null;
  private state: 'closed' | 'connecting' | 'open' = 'closed';

  constructor(
    url: string,
    options: Partial<typeof WebSocketManager.prototype.options> = {},
  ) {
    this.url = url;
    this.options = {
      maxReconnectAttempts: options.maxReconnectAttempts || 5,
      reconnectInterval: options.reconnectInterval || 3000,
      heartbeatInterval: options.heartbeatInterval || 30000,
    };

    if (url) this.init();
  }

  public static getInstance(
    url: string = '',
    options?: Partial<typeof WebSocketManager.prototype.options>,
  ): WebSocketManager {
    if (!WebSocketManager.instance) {
      WebSocketManager.instance = new WebSocketManager(url, options);
    }
    const manager = WebSocketManager.instance;
    // A child can subscribe before the layout supplies the authenticated URL.
    if (url && manager.url !== url) {
      manager.close();
      manager.url = url;
      manager.init();
    }
    return manager;
  }

  private init() {
    try {
      const url = new URL(this.url, window.location.href);
      url.protocol = url.protocol === 'https:' ? 'wss:' : 'ws:';
      url.pathname = url.pathname.replace(/\/?$/, '/websocket');
      this.state = 'connecting';
      this.emit('connecting');
      const socket = new WebSocket(url.href);
      this.socket = socket;
      this.setupEventListeners(socket);
    } catch (error) {
      this.handleError(error);
    }
  }

  private setupEventListeners(socket: WebSocket) {
    socket.onopen = () => {
      if (socket !== this.socket) return;
      this.state = 'open';
      this.reconnectAttempts = 0;
      this.startHeartbeat();
      this.emit('open');
    };

    socket.onmessage = (event) => {
      if (socket === this.socket) this.dispatchMessage(JSON.parse(event.data));
    };

    socket.onclose = () => {
      if (socket !== this.socket) return;
      this.socket = null;
      this.stopHeartbeat();
      this.state = 'closed';
      this.emit('close');
      if (this.reconnectAttempts++ < this.options.maxReconnectAttempts) {
        this.reconnectTimer = setTimeout(() => {
          this.reconnectTimer = null;
          this.init();
        }, this.options.reconnectInterval);
      }
    };
  }

  public subscribe(topic: SockMessageType, callback: (v: any) => void) {
    const topicSubscriptions = this.subscriptions.get(topic) || new Set();

    if (!topicSubscriptions.has(callback)) {
      topicSubscriptions.add(callback);
      this.subscriptions.set(topic, topicSubscriptions);

      const subscriptionMessage = { action: 'subscribe', topic };
      this.send(subscriptionMessage);
    }
  }

  public unsubscribe(topic: SockMessageType, callback: (v: any) => void) {
    const topicSubscriptions = this.subscriptions.get(topic) || new Set();
    if (topicSubscriptions.has(callback)) {
      topicSubscriptions.delete(callback);

      const unsubscribeMessage = { action: 'unsubscribe', topic };
      this.send(unsubscribeMessage);
    }
  }

  public send(message: any) {
    if (this.socket?.readyState === WebSocket.OPEN) {
      this.socket.send(JSON.stringify(message));
    }
  }

  private dispatchMessage(message: any) {
    const { type, ...others } = message;
    const topicSubscriptions = this.subscriptions.get(type) || new Set();

    [...topicSubscriptions].forEach((callback) => callback(others));
  }

  private startHeartbeat() {
    this.heartbeatTimeout = setInterval(() => {
      this.send({ type: 'heartbeat' });
    }, this.options.heartbeatInterval);
  }

  private stopHeartbeat() {
    if (this.heartbeatTimeout) {
      clearInterval(this.heartbeatTimeout);
    }
  }

  public close() {
    if (this.reconnectTimer) clearTimeout(this.reconnectTimer);
    this.reconnectTimer = null;
    this.reconnectAttempts = 0;
    this.stopHeartbeat();
    this.url = '';
    const socket = this.socket;
    this.socket = null;
    this.state = 'closed';
    if (socket) {
      socket.close();
      this.emit('close');
    }
  }

  private handleError(error: any) {
    console.error(intl.get('WebSocket错误'), error);
    this.emit('error', error);
  }

  public on(event: string, listener: Function) {
    // this.addListener(event, listener);
  }

  public emit(event: string, data?: any) {
    // this.listeners(event).forEach((listener) => listener(data));
  }
}

export default WebSocketManager;
