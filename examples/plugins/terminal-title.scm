;;; A rolling whole-session summary in the terminal title. Port of
;;; `terminal-title` from the OpenCode plugins.
;;;
;;; Set a model in ~/.config/intron/plugins.json:
;;;
;;;   { "terminal-title": { "model": "opencode-go/claude-haiku-5-5" } }
;;;
;;; The summary is persisted in plugin state, so a restart keeps the thread.
;;; intron has one process and one session, so the OpenCode TUI/server RPC
;;; split collapses into a single event handler.

(define (field alist key default)
  (let ((pair (assoc key alist)))
    (if pair (cdr pair) default)))

(define (trim text)
  (let loop ((start 0))
    (if (and (< start (string-length text))
             (char=? (string-ref text start) #\space))
        (loop (+ start 1))
        (let loop-end ((end (string-length text)))
          (if (and (> end start)
                   (char=? (string-ref text (- end 1)) #\space))
              (loop-end (- end 1))
              (substring text start end))))))

(define (first-line text)
  (let loop ((index 0) (out ""))
    (if (= index (string-length text))
        out
        (let ((ch (string-ref text index)))
          (if (or (char=? ch #\newline) (char=? ch #\return))
              out
              (loop (+ index 1) (string-append out (string ch))))))))

(define (title-of text)
  (let ((line (trim (first-line text))))
    (if (> (string-length line) 60)
        (string-append (substring line 0 59) "…")
        line)))

(define-plugin
  "terminal-title"
  "A rolling summary of the whole session in the terminal title"
  (let ((model (plugin/option "model")))
    (if (and (string? model)
             (not (string=? model ""))
             (not (string=? model "none")))
        (begin
          (register-event!
            "run-end"
            (lambda (event)
              (let* ((previous (plugin/storage-get "summary"))
                     (memory (if (string? previous) previous "(none; first turn)"))
                     (result
                       (host/try-generate-text
                         (string-append
                           "You maintain a rolling summary and a terminal title for one "
                           "intron session. Merge the latest turn into the previous "
                           "summary, keeping what still matters. The title is one short "
                           "phrase about the whole session. Use plain prose, no Markdown. "
                           "Reply with the title on the first line and the summary after it.\n\n"
                           "Previous summary:\n" memory "\n\nLatest turn:\n"
                           (session/transcript 12000))
                         (if (string=? model "default") "" model))))
                (if (field result "ok" #f)
                    (let ((reply (field result "text" "")))
                      (plugin/storage-set! "summary" reply)
                      (let ((title (title-of reply)))
                        (if (not (string=? title ""))
                            (host/terminal-title! title))))))))
          (lambda () #f))
        (lambda () #f))))
