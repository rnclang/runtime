; A program of two cases, as the conformance harness builds one: standard
; input names the case and gives its arguments in the typed notation.
;
; Case 0:
;
;   param data: bytes
;   param wait: duration = 1s
;   output: [data, wait]
;
; Case 1:
;
;   type Server:
;       host: string
;       port: int? = 80
;       zone?: string
;   param server: Server
;   output: server

%position = type { ptr, i64, i64, i64 }
%field = type { ptr, i64 }
%record = type { ptr, i64, ptr, i64 }
%member = type { ptr, i64, ptr, i64, ptr, ptr }
%type = type { i64, ptr, ptr, ptr }
%param = type { ptr, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, i64, i64, i64, ptr, ptr, i64, i64, i64, ptr, i64 }
%program = type { ptr, i64, ptr, i64, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, ptr, i64 }

@main.rcl = private constant [8 x i8] c"main.rcl"
@positions = private constant [1 x %position] [
  %position { ptr @main.rcl, i64 8, i64 1, i64 1 }
]

@data = private constant [4 x i8] c"data"
@wait = private constant [4 x i8] c"wait"
@bytes = private constant [5 x i8] c"bytes"
@duration = private constant [8 x i8] c"duration"
@second = private constant [2 x i8] c"1s"
@type.bytes = private constant %type { i64 8, ptr null, ptr null, ptr null }
@type.duration = private constant %type { i64 5, ptr null, ptr null, ptr null }

@params.0 = private constant [2 x %param] [
  %param {
    ptr @data, i64 4, ptr @data, i64 4, ptr @type.bytes, ptr @bytes, i64 5,
    ptr null, i64 0, ptr null, i64 0, i64 0, i64 0, ptr null, ptr null, i64 0, i64 0, i64 0, ptr null, i64 0
  },
  %param {
    ptr @wait, i64 4, ptr @wait, i64 4, ptr @type.duration, ptr @duration, i64 8,
    ptr @second, i64 2, ptr null, i64 0, i64 0, i64 1, ptr @wait.default, ptr null, i64 0, i64 0, i64 0, ptr null, i64 0
  }
]
@program.0 = private constant %program {
  ptr @positions, i64 1, ptr @params.0, i64 2, i64 2, ptr null, i64 0, ptr @output.0, ptr null, i64 0,
  ptr null, i64 0, ptr null, i64 0, ptr null, i64 0,
  ptr null, ptr null, i64 0, ptr null, i64 0, ptr null,
  ptr null, i64 0
}

@server = private constant [6 x i8] c"server"
@name = private constant [6 x i8] c"Server"
@host = private constant [4 x i8] c"host"
@port = private constant [4 x i8] c"port"
@zone = private constant [4 x i8] c"zone"
@eighty = private constant [2 x i8] c"80"
@fields = private constant [3 x %field] [
  %field { ptr @host, i64 4 },
  %field { ptr @port, i64 4 },
  %field { ptr @zone, i64 4 }
]
@record = private constant %record { ptr @name, i64 6, ptr @fields, i64 3 }
@type.int = private constant %type { i64 3, ptr null, ptr null, ptr null }
@type.string = private constant %type { i64 7, ptr null, ptr null, ptr null }
@type.port = private constant %type { i64 1, ptr @type.int, ptr null, ptr null }
@members = private constant [3 x %member] [
  %member { ptr @type.string, i64 0, ptr null, i64 0, ptr null, ptr null },
  %member { ptr @type.port, i64 0, ptr @eighty, i64 2, ptr null, ptr null },
  %member { ptr @type.string, i64 1, ptr null, i64 0, ptr null, ptr null }
]
@type.server = private constant %type { i64 11, ptr null, ptr @record, ptr @members }

@params.1 = private constant [1 x %param] [
  %param {
    ptr @server, i64 6, ptr @server, i64 6, ptr @type.server, ptr @name, i64 6,
    ptr null, i64 0, ptr null, i64 0, i64 0, i64 0, ptr null, ptr null, i64 0, i64 0, i64 0, ptr null, i64 0
  }
]
@program.1 = private constant %program {
  ptr @positions, i64 1, ptr @params.1, i64 1, i64 1, ptr null, i64 0, ptr @output.1, ptr null, i64 0,
  ptr null, i64 0, ptr null, i64 0, ptr null, i64 0,
  ptr null, ptr null, i64 0, ptr null, i64 0, ptr null,
  ptr null, i64 0
}

@cases = private constant [2 x ptr] [ptr @program.0, ptr @program.1]

define i32 @main(i32 %argc, ptr %argv) {
entry:
  call void @rcl_abi_1()
  %status = call i32 @rcl_run_case(i32 %argc, ptr %argv, ptr @cases, i64 2, ptr null)
  ret i32 %status
}

define internal i32 @wait.default(ptr %ctx, ptr %frame, ptr %out) {
entry:
  call void @rcl_v_duration(i64 1000000000, ptr %out)
  ret i32 0
}

define internal i32 @output.0(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %items = alloca [2 x [2 x i64]], align 8
  store [2 x [2 x i64]] zeroinitializer, ptr %items, align 8
  %first = getelementptr inbounds [2 x i64], ptr %items, i64 0
  %second = getelementptr inbounds [2 x i64], ptr %items, i64 1
  %data = call ptr @rcl_frame_get(ptr %frame, i64 0, i64 0)
  call void @rcl_v_copy(ptr %data, ptr %first)
  %wait = call ptr @rcl_frame_get(ptr %frame, i64 0, i64 1)
  call void @rcl_v_copy(ptr %wait, ptr %second)
  call void @rcl_list_new(ptr %items, i64 2, ptr %out)
  call void @rcl_v_drop(ptr %first)
  call void @rcl_v_drop(ptr %second)
  ret i32 0
}

define internal i32 @output.1(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %server = call ptr @rcl_frame_get(ptr %frame, i64 0, i64 0)
  call void @rcl_v_copy(ptr %server, ptr %out)
  ret i32 0
}
