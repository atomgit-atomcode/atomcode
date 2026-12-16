// Run a selected plugin handler over a private in-memory HTTP connection.
// The caller owns route selection, authorization, deadlines and response limits.
import {createServer, request} from 'node:http'
import {duplexPair} from 'node:stream'

export async function dispatchHandler(handler, {method, path, headers, body, signal}, peer) {
  signal.throwIfAborted()
  if (method?.toUpperCase() === 'CONNECT') throw Error('A plugin HTTP route cannot open a tunnel')
  const [clientSocket, serverSocket] = duplexPair()
  const server = createServer()
  const close = () => {
    clientSocket.destroy()
    serverSocket.destroy()
  }
  try {
    const reply = new Promise((resolve, reject) => {
      const outgoing = request({
        method, path, headers: {...headers, connection:'close'},
        createConnection: () => clientSocket, signal,
      })
      // A handler may destroy its response before writing any headers.
      // A duplexPair has independent destruction on its two ends.
      serverSocket.once('close', () => {
        if (!serverSocket.writableFinished) outgoing.destroy(Error('Plugin HTTP response interrupted'))
      })
      outgoing.once('upgrade', (_, socket) => {
        socket.destroy()
        reject(Error('A plugin HTTP route cannot upgrade the connection'))
      })
      outgoing.once('error', reject)
      outgoing.once('close', close)
      outgoing.once('response', resolve)
      server.once('request', (incoming, response) => {
        Promise.resolve().then(() => handler(incoming, response, peer)).catch(error => {
          outgoing.destroy(error)
          close()
        })
      })
      server.emit('connection', serverSocket)
      outgoing.end(body)
    })
    return await reply
  } catch (error) {
    close()
    throw error
  }
}
