; A scenario written by hand in the place of `runcil build`.
; It uses the C interface, version 1. `cargo xtask abi-test` links it
; against a pack with the linker of the Rust release and runs it. The
; scenario:
;
;   primary param name: string = "world"
;   param count: int = 2
;   param label: map[string] = {}
;
;   values:
;       greeting = "Hello, " + name
;       words = ["one", "two"]
;
;   @tags(greet)
;   message greeting
;
;   @tags(show)
;   local.exec "sh -c 'printf \"%s %s\" \"$$GREETING\" \"$$*\"' sh $words three" as shown:
;       when: not (count + 1 == 4) and count != 0
;       title: "Print $(name)"
;       env:
;           GREETING: greeting
;       readOnly: true
;       policy:
;           attempts: 2
;           failedWhen: result.text == "Hello, nobody one two three"
;
;   output [shown.text, shown.exitCode, count + 1, true, null, args]
;
; The command line spreads `words` into two words, so `cmd` joins three
; lists: the plain words before it, `words`, and the plain word after it.
; Every result of `exec` has `output` after the common fields, so `text` is
; the field 13 and `exitCode` the field 12. The guard, the title, the
; policies and the session before the head are properties of the step.
; `local` is a session without a declaration: a row of the kind undeclared
; with the symbol of its type, the machine of the program. The expressions of the step
; receive the frame of the step: the names of the scenario are one frame
; outward, and `failedWhen` reads the result of each try in the slot
; `result` (2) of the frame of the step, so the name `nobody` fails both
; tries.
;
; The task puts the target triple and the data layout of the pack before it,
; and then abi.ll of the pack with the declarations of the functions and of
; the operation and session type symbols, as a generated module has them.
; The module declares none of its own.

%v = type { i64, i64 }
%field = type { ptr, i64 }
%record = type { ptr, i64, ptr, i64 }
%pos = type { ptr, i64, i64, i64 }
%arg = type { ptr, i64, i64, ptr, i64, ptr, i64 }
%prop = type { i64, i64, ptr, ptr, i64, ptr }
%step = type { i64, ptr, i64, i64, ptr, i64, ptr, i64, ptr, ptr, i64, ptr, i64, i64 }
%type = type { i64, ptr, ptr, ptr }
%param = type { ptr, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, i64, i64, i64, ptr, ptr, i64, i64, i64, ptr, i64 }
%session = type { i64, ptr, i64, ptr, ptr, ptr, i64, ptr, i64 }
%source = type { ptr, i64, ptr }
%tag = type { ptr, i64 }
%read = type { ptr, i64, i64 }
%sel.step = type { ptr, i64, ptr, i64, i64 }
%sel = type { ptr, ptr, i64, ptr, i64 }
%program = type { ptr, i64, ptr, i64, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, ptr, i64 }

@s.file = private unnamed_addr constant [8 x i8] c"main.rcl"
@s.tool = private unnamed_addr constant [12 x i8] c"runcil 0.3.1"
@s.name = private unnamed_addr constant [4 x i8] c"name"
@s.count = private unnamed_addr constant [5 x i8] c"count"
@s.string = private unnamed_addr constant [6 x i8] c"string"
@s.int = private unnamed_addr constant [3 x i8] c"int"
@s.world.text = private unnamed_addr constant [7 x i8] c"\22world\22"
@s.two = private unnamed_addr constant [1 x i8] c"2"
@s.doc = private unnamed_addr constant [19 x i8] c"Who to greet today."
@s.world = private unnamed_addr constant [5 x i8] c"world"
@s.hello = private unnamed_addr constant [7 x i8] c"Hello, "
@s.text = private unnamed_addr constant [4 x i8] c"text"
@s.cmd = private unnamed_addr constant [3 x i8] c"cmd"
@s.readOnly = private unnamed_addr constant [8 x i8] c"readOnly"
@s.sh = private unnamed_addr constant [2 x i8] c"sh"
@s.c = private unnamed_addr constant [2 x i8] c"-c"
@s.script = private unnamed_addr constant [31 x i8] c"printf \22%s %s\22 \22$GREETING\22 \22$*\22"
@s.print = private unnamed_addr constant [6 x i8] c"Print "
@s.env = private unnamed_addr constant [3 x i8] c"env"
@s.GREETING = private unnamed_addr constant [8 x i8] c"GREETING"
@s.word.one = private unnamed_addr constant [3 x i8] c"one"
@s.word.two = private unnamed_addr constant [3 x i8] c"two"
@s.word.three = private unnamed_addr constant [5 x i8] c"three"
@s.nobody = private unnamed_addr constant [27 x i8] c"Hello, nobody one two three"

@s.local = private unnamed_addr constant [5 x i8] c"local"
@s.args = private unnamed_addr constant [4 x i8] c"Args"
@s.label = private unnamed_addr constant [5 x i8] c"label"
@s.map = private unnamed_addr constant [11 x i8] c"map[string]"
@s.empty = private unnamed_addr constant [2 x i8] c"{}"
@fields = private constant [3 x %field] [
  %field { ptr @s.name, i64 4 },
  %field { ptr @s.count, i64 5 },
  %field { ptr @s.label, i64 5 }
]
@args.ty = private constant %record { ptr @s.args, i64 4, ptr @fields, i64 3 }

@positions = private constant [12 x %pos] [
  %pos { ptr @s.file, i64 8, i64 1, i64 1 },
  %pos { ptr @s.file, i64 8, i64 8, i64 1 },
  %pos { ptr @s.file, i64 8, i64 10, i64 1 },
  %pos { ptr @s.file, i64 8, i64 11, i64 17 },
  %pos { ptr @s.file, i64 8, i64 10, i64 6 },
  %pos { ptr @s.file, i64 8, i64 15, i64 15 },
  %pos { ptr @s.file, i64 8, i64 5, i64 5 },
  %pos { ptr @s.file, i64 8, i64 17, i64 41 },
  %pos { ptr @s.file, i64 8, i64 6, i64 5 },
  %pos { ptr @s.file, i64 8, i64 14, i64 9 },
  %pos { ptr @s.file, i64 8, i64 18, i64 23 },
  %pos { ptr @s.file, i64 8, i64 19, i64 25 }
]

@type.int = private constant %type { i64 3, ptr null, ptr null, ptr null }
@type.string = private constant %type { i64 7, ptr null, ptr null, ptr null }
@type.labels = private constant %type { i64 10, ptr @type.string, ptr null, ptr null }

@params = private constant [3 x %param] [
  %param { ptr @s.name, i64 4, ptr @s.name, i64 4, ptr @type.string, ptr @s.string, i64 6, ptr @s.world.text, i64 7, ptr @s.doc, i64 19, i64 1, i64 0, ptr @default.name, ptr null, i64 0, i64 0, i64 0, ptr null, i64 0 },
  %param { ptr @s.count, i64 5, ptr @s.count, i64 5, ptr @type.int, ptr @s.int, i64 3, ptr @s.two, i64 1, ptr null, i64 0, i64 0, i64 1, ptr @default.count, ptr null, i64 0, i64 0, i64 0, ptr null, i64 0 },
  %param { ptr @s.label, i64 5, ptr @s.label, i64 5, ptr @type.labels, ptr @s.map, i64 11, ptr @s.empty, i64 2, ptr null, i64 0, i64 0, i64 5, ptr @default.label, ptr null, i64 0, i64 0, i64 0, ptr null, i64 0 }
]

@args.message = private constant [1 x %arg] [
  %arg { ptr @s.text, i64 4, i64 1, ptr @arg.text, i64 0, ptr null, i64 0 }
]

; The position of the key GREETING, for rcl_map_new.
@keys.env = private constant [1 x i32] [i32 9]

@args.exec = private constant [3 x %arg] [
  %arg { ptr @s.cmd, i64 3, i64 4, ptr @arg.cmd, i64 0, ptr null, i64 0 },
  %arg { ptr @s.env, i64 3, i64 9, ptr @arg.env, i64 0, ptr null, i64 0 },
  %arg { ptr @s.readOnly, i64 8, i64 5, ptr @arg.readOnly, i64 0, ptr null, i64 0 }
]

; The kinds come from `session_kinds` of abi.json: undeclared = 2. An
; address names a row, so the table has no unnamed_addr.
@sessions = private constant [1 x %session] [
  %session { i64 2, ptr @s.local, i64 5, ptr @rcl_session_local, ptr null, ptr null, i64 0, ptr null, i64 0 }
]

; The keys come from `properties` of abi.json: when = 0, title = 1,
; policy.attempts = 4, policy.failedWhen = 8, target = 20.
@props.exec = private constant [5 x %prop] [
  %prop { i64 0, i64 3, ptr @guard, ptr null, i64 0, ptr null },
  %prop { i64 1, i64 2, ptr @title, ptr null, i64 0, ptr null },
  %prop { i64 4, i64 10, ptr @policy.attempts, ptr null, i64 0, ptr null },
  %prop { i64 8, i64 11, ptr @policy.failedWhen, ptr null, i64 0, ptr null },
  %prop { i64 20, i64 2, ptr null, ptr null, i64 0, ptr @sessions }
]

@steps = private constant [4 x %step] [
  %step { i64 0, ptr null, i64 6, i64 2, ptr null, i64 0, ptr null, i64 0, ptr @value.greeting, ptr null, i64 0, ptr null, i64 0, i64 0 },
  %step { i64 0, ptr null, i64 8, i64 3, ptr null, i64 0, ptr null, i64 0, ptr @value.words, ptr null, i64 0, ptr null, i64 0, i64 0 },
  %step { i64 1, ptr @rcl_op_message, i64 1, i64 0, ptr @args.message, i64 1, ptr null, i64 0, ptr null, ptr null, i64 0, ptr null, i64 0, i64 0 },
  %step { i64 1, ptr @rcl_op_exec, i64 2, i64 5, ptr @args.exec, i64 3, ptr @props.exec, i64 5, ptr null, ptr null, i64 0, ptr null, i64 0, i64 0 }
]

; The tags in the order of their bytes, and one row of the selection for
; each step: what `@tags` names, and the steps and values that it reads.
@s.greet = private unnamed_addr constant [5 x i8] c"greet"
@s.show = private unnamed_addr constant [4 x i8] c"show"
@tags = private constant [2 x %tag] [
  %tag { ptr @s.greet, i64 5 },
  %tag { ptr @s.show, i64 4 }
]
@tags.greet = private constant [1 x i64] [i64 0]
@tags.show = private constant [1 x i64] [i64 1]
@reads.message = private constant [1 x %read] [
  %read { ptr @steps, i64 1, i64 0 }
]
@reads.exec = private constant [2 x %read] [
  %read { ptr getelementptr inbounds ([4 x %step], ptr @steps, i64 0, i64 1), i64 4, i64 0 },
  %read { ptr @steps, i64 9, i64 0 }
]
@reads.output = private constant [1 x %read] [
  %read { ptr getelementptr inbounds ([4 x %step], ptr @steps, i64 0, i64 3), i64 7, i64 1 }
]
@sel.steps = private constant [4 x %sel.step] [
  %sel.step zeroinitializer,
  %sel.step zeroinitializer,
  %sel.step { ptr @tags.greet, i64 1, ptr @reads.message, i64 1, i64 0 },
  %sel.step { ptr @tags.show, i64 1, ptr @reads.exec, i64 2, i64 1 }
]
@sel = private constant %sel { ptr @sel.steps, ptr null, i64 0, ptr @reads.output, i64 1 }

; The digest is that of no file; the task looks for it in the record.
@digest = private constant [32 x i8] c"0123456789abcdef0123456789abcdef"
@sources = private constant [1 x %source] [
  %source { ptr @s.file, i64 8, ptr @digest }
]

@program = private constant %program {
  ptr @positions, i64 12,
  ptr @params, i64 3,
  i64 6,
  ptr @steps, i64 4,
  ptr @output,
  ptr null, i64 0,
  ptr @sessions, i64 1,
  ptr @s.file, i64 8, ptr @sources, i64 1,
  ptr @sel, ptr @tags, i64 2, ptr null, i64 0, ptr @rcl_selection,
  ptr @s.tool, i64 12
}

define i32 @main(i32 %argc, ptr %argv) {
entry:
  call void @rcl_abi_1()
  %status = call i32 @rcl_run(i32 %argc, ptr %argv, ptr @program)
  ret i32 %status
}

define internal i32 @default.name(ptr %ctx, ptr %frame, ptr %out) {
entry:
  call void @rcl_v_str(ptr @s.world, i64 5, ptr %out)
  ret i32 0
}

define internal i32 @default.label(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %status = call i32 @rcl_map_new(ptr %ctx, ptr null, ptr null, i64 0, ptr %out)
  ret i32 %status
}

define internal i32 @default.count(ptr %ctx, ptr %frame, ptr %out) {
entry:
  call void @rcl_v_int(i64 2, ptr %out)
  ret i32 0
}

; greeting = "Hello, " + name
define internal i32 @value.greeting(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %t0 = alloca %v
  store %v zeroinitializer, ptr %t0
  call void @rcl_v_str(ptr @s.hello, i64 7, ptr %t0)
  %name = call ptr @rcl_frame_get(ptr %frame, i64 0, i64 0)
  call void @rcl_str_concat(ptr %t0, ptr %name, ptr %out)
  call void @rcl_v_drop(ptr %t0)
  ret i32 0
}

; words = ["one", "two"]
define internal i32 @value.words(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %items = alloca [2 x %v]
  store [2 x %v] zeroinitializer, ptr %items
  %i0 = getelementptr [2 x %v], ptr %items, i64 0, i64 0
  %i1 = getelementptr [2 x %v], ptr %items, i64 0, i64 1
  call void @rcl_v_str(ptr @s.word.one, i64 3, ptr %i0)
  call void @rcl_v_str(ptr @s.word.two, i64 3, ptr %i1)
  call void @rcl_list_new(ptr %items, i64 2, ptr %out)
  call void @rcl_v_drop(ptr %i0)
  call void @rcl_v_drop(ptr %i1)
  ret i32 0
}

; message greeting
define internal i32 @arg.text(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %greeting = call ptr @rcl_frame_get(ptr %frame, i64 1, i64 2)
  call void @rcl_v_copy(ptr %greeting, ptr %out)
  ret i32 0
}

; "sh -c '...' sh $words three": the plain words before `words`, `words`,
; and the plain word after it, joined
define internal i32 @arg.cmd(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %head = alloca [4 x %v]
  %tail = alloca %v
  %parts = alloca [3 x %v]
  store [4 x %v] zeroinitializer, ptr %head
  store %v zeroinitializer, ptr %tail
  store [3 x %v] zeroinitializer, ptr %parts
  %h0 = getelementptr [4 x %v], ptr %head, i64 0, i64 0
  %h1 = getelementptr [4 x %v], ptr %head, i64 0, i64 1
  %h2 = getelementptr [4 x %v], ptr %head, i64 0, i64 2
  %h3 = getelementptr [4 x %v], ptr %head, i64 0, i64 3
  %p0 = getelementptr [3 x %v], ptr %parts, i64 0, i64 0
  %p1 = getelementptr [3 x %v], ptr %parts, i64 0, i64 1
  %p2 = getelementptr [3 x %v], ptr %parts, i64 0, i64 2
  call void @rcl_v_str(ptr @s.sh, i64 2, ptr %h0)
  call void @rcl_v_str(ptr @s.c, i64 2, ptr %h1)
  call void @rcl_v_str(ptr @s.script, i64 31, ptr %h2)
  call void @rcl_v_str(ptr @s.sh, i64 2, ptr %h3)
  call void @rcl_list_new(ptr %head, i64 4, ptr %p0)
  %words = call ptr @rcl_frame_get(ptr %frame, i64 1, i64 3)
  call void @rcl_v_copy(ptr %words, ptr %p1)
  call void @rcl_v_str(ptr @s.word.three, i64 5, ptr %tail)
  call void @rcl_list_new(ptr %tail, i64 1, ptr %p2)
  call void @rcl_list_concat(ptr %parts, i64 3, ptr %out)
  call void @rcl_v_drop(ptr %h0)
  call void @rcl_v_drop(ptr %h1)
  call void @rcl_v_drop(ptr %h2)
  call void @rcl_v_drop(ptr %h3)
  call void @rcl_v_drop(ptr %tail)
  call void @rcl_v_drop(ptr %p0)
  call void @rcl_v_drop(ptr %p1)
  call void @rcl_v_drop(ptr %p2)
  ret i32 0
}

; env: GREETING: greeting
define internal i32 @arg.env(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %entries = alloca [2 x %v]
  store [2 x %v] zeroinitializer, ptr %entries
  %k0 = getelementptr [2 x %v], ptr %entries, i64 0, i64 0
  %v0 = getelementptr [2 x %v], ptr %entries, i64 0, i64 1
  call void @rcl_v_str(ptr @s.GREETING, i64 8, ptr %k0)
  %greeting = call ptr @rcl_frame_get(ptr %frame, i64 1, i64 2)
  call void @rcl_v_copy(ptr %greeting, ptr %v0)
  %status = call i32 @rcl_map_new(ptr %ctx, ptr @keys.env, ptr %entries, i64 1, ptr %out)
  call void @rcl_v_drop(ptr %k0)
  call void @rcl_v_drop(ptr %v0)
  ret i32 %status
}

; readOnly: true
define internal i32 @arg.readOnly(ptr %ctx, ptr %frame, ptr %out) {
entry:
  call void @rcl_v_bool(i32 1, ptr %out)
  ret i32 0
}

; not (count + 1 == 4) and count != 0
define internal i32 @guard(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %t0 = alloca %v
  %t1 = alloca %v
  %t2 = alloca %v
  %t3 = alloca %v
  store %v zeroinitializer, ptr %t0
  store %v zeroinitializer, ptr %t1
  store %v zeroinitializer, ptr %t2
  store %v zeroinitializer, ptr %t3
  %count = call ptr @rcl_frame_get(ptr %frame, i64 1, i64 1)
  call void @rcl_v_int(i64 1, ptr %t0)
  %sum = call i32 @rcl_int_add(ptr %ctx, i32 3, ptr %count, ptr %t0, ptr %t1)
  %failed = icmp ne i32 %sum, 0
  br i1 %failed, label %exit, label %compare

compare:
  call void @rcl_v_int(i64 4, ptr %t0)
  call void @rcl_eq(ptr %t1, ptr %t0, ptr %t2)
  call void @rcl_not(ptr %t2, ptr %t3)
  %left = call i32 @rcl_v_truth(ptr %t3)
  %short = icmp eq i32 %left, 0
  br i1 %short, label %false, label %right

false:
  call void @rcl_v_bool(i32 0, ptr %out)
  br label %exit

right:
  call void @rcl_v_int(i64 0, ptr %t0)
  call void @rcl_ne(ptr %count, ptr %t0, ptr %out)
  br label %exit

exit:
  %status = phi i32 [ %sum, %entry ], [ 0, %false ], [ 0, %right ]
  call void @rcl_v_drop(ptr %t0)
  call void @rcl_v_drop(ptr %t1)
  call void @rcl_v_drop(ptr %t2)
  call void @rcl_v_drop(ptr %t3)
  ret i32 %status
}

; attempts: 2
define internal i32 @policy.attempts(ptr %ctx, ptr %frame, ptr %out) {
entry:
  call void @rcl_v_int(i64 2, ptr %out)
  ret i32 0
}

; failedWhen: result.text == "Hello, nobody one two three"
define internal i32 @policy.failedWhen(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %text = alloca %v
  %want = alloca %v
  store %v zeroinitializer, ptr %text
  store %v zeroinitializer, ptr %want
  %result = call ptr @rcl_frame_get(ptr %frame, i64 0, i64 2)
  call void @rcl_rec_get(ptr %result, i64 13, ptr %text)
  call void @rcl_v_str(ptr @s.nobody, i64 27, ptr %want)
  call void @rcl_eq(ptr %text, ptr %want, ptr %out)
  call void @rcl_v_drop(ptr %text)
  call void @rcl_v_drop(ptr %want)
  ret i32 0
}

; "Print $(name)"
define internal i32 @title(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %parts = alloca [2 x %v]
  store [2 x %v] zeroinitializer, ptr %parts
  %p0 = getelementptr [2 x %v], ptr %parts, i64 0, i64 0
  %p1 = getelementptr [2 x %v], ptr %parts, i64 0, i64 1
  call void @rcl_v_str(ptr @s.print, i64 6, ptr %p0)
  %name = call ptr @rcl_frame_get(ptr %frame, i64 1, i64 0)
  call void @rcl_v_copy(ptr %name, ptr %p1)
  %status = call i32 @rcl_str_build(ptr %ctx, i32 2, ptr %parts, i64 2, ptr %out)
  call void @rcl_v_drop(ptr %p0)
  call void @rcl_v_drop(ptr %p1)
  ret i32 %status
}

; [shown.text, shown.exitCode, count + 1, true, run.id != "", args]
; `true` says that the unknown value of a dry run is not null.
define internal i32 @output(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %items = alloca [7 x %v]
  %args = alloca [3 x %v]
  store [3 x %v] zeroinitializer, ptr %args
  %a0 = getelementptr [3 x %v], ptr %args, i64 0, i64 0
  %a1 = getelementptr [3 x %v], ptr %args, i64 0, i64 1
  %a2 = getelementptr [3 x %v], ptr %args, i64 0, i64 2
  %one = alloca %v
  %run = alloca %v
  %id = alloca %v
  %none = alloca %v
  store [7 x %v] zeroinitializer, ptr %items
  store %v zeroinitializer, ptr %one
  store %v zeroinitializer, ptr %run
  store %v zeroinitializer, ptr %id
  store %v zeroinitializer, ptr %none
  %i0 = getelementptr [7 x %v], ptr %items, i64 0, i64 0
  %i1 = getelementptr [7 x %v], ptr %items, i64 0, i64 1
  %i2 = getelementptr [7 x %v], ptr %items, i64 0, i64 2
  %i3 = getelementptr [7 x %v], ptr %items, i64 0, i64 3
  %i4 = getelementptr [7 x %v], ptr %items, i64 0, i64 4
  %i5 = getelementptr [7 x %v], ptr %items, i64 0, i64 5
  %i6 = getelementptr [7 x %v], ptr %items, i64 0, i64 6
  %shown = call ptr @rcl_frame_get(ptr %frame, i64 0, i64 4)
  %base = call i32 @rcl_v_known(ptr %ctx, ptr %shown, i32 0)
  %unknown = icmp ne i32 %base, 0
  br i1 %unknown, label %exit, label %known

known:
  call void @rcl_rec_get(ptr %shown, i64 13, ptr %i0)
  call void @rcl_rec_get(ptr %shown, i64 12, ptr %i1)
  %count = call ptr @rcl_frame_get(ptr %frame, i64 0, i64 1)
  call void @rcl_v_int(i64 1, ptr %one)
  %sum = call i32 @rcl_int_add(ptr %ctx, i32 7, ptr %count, ptr %one, ptr %i2)
  %failed = icmp ne i32 %sum, 0
  br i1 %failed, label %exit, label %rest

rest:
  call void @rcl_v_unknown(ptr %none)
  call void @rcl_is_null(ptr %none, ptr %one)
  call void @rcl_not(ptr %one, ptr %i3)
  call void @rcl_run_record(ptr %ctx, ptr %run)
  call void @rcl_rec_get(ptr %run, i64 1, ptr %id)
  call void @rcl_v_str(ptr @s.file, i64 0, ptr %none)
  call void @rcl_ne(ptr %id, ptr %none, ptr %i4)
  call void @rcl_frame_arg(ptr %frame, i64 0, i64 0, ptr %a0)
  call void @rcl_frame_arg(ptr %frame, i64 0, i64 1, ptr %a1)
  call void @rcl_frame_arg(ptr %frame, i64 0, i64 5, ptr %a2)
  call void @rcl_rec_get(ptr %run, i64 2, ptr %i5)
  call void @rcl_rec_new(ptr @args.ty, ptr %args, ptr %i6)
  call void @rcl_list_new(ptr %items, i64 7, ptr %out)
  br label %exit

exit:
  %status = phi i32 [ %base, %entry ], [ %sum, %known ], [ 0, %rest ]
  call void @rcl_v_drop(ptr %one)
  call void @rcl_v_drop(ptr %run)
  call void @rcl_v_drop(ptr %id)
  call void @rcl_v_drop(ptr %none)
  call void @rcl_v_drop(ptr %i0)
  call void @rcl_v_drop(ptr %i1)
  call void @rcl_v_drop(ptr %i2)
  call void @rcl_v_drop(ptr %i3)
  call void @rcl_v_drop(ptr %i4)
  call void @rcl_v_drop(ptr %i5)
  call void @rcl_v_drop(ptr %i6)
  call void @rcl_v_drop(ptr %a0)
  call void @rcl_v_drop(ptr %a1)
  call void @rcl_v_drop(ptr %a2)
  ret i32 %status
}
